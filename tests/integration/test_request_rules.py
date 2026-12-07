"""A project's rules for some of its requests (design specification
section 4.6, ADR 0109).

`[[tool.muru.requests]]` rules say what some of an application's
requests may do: their body size and timeouts, whether the edge receives
their upload, how their responses are compressed and which headers they
carry. A rule selects requests as a worker group does, by path pattern
and by method, and a request takes each key from the first rule in rank
that sets it. The rules are the project's, so they hold under `muructl
run` and `muructl serve` as under the daemon, and an upload a rule
declares is received at the edge there too, spooled and handed to the
application through `muru.uploads` (section 4.11).
"""

from __future__ import annotations

import gzip
import hashlib
import http.client
import json
import os
import subprocess
import sys
from pathlib import Path

import brotli
import test_serve
import zstandard
from support import server as support

APPLICATION = """
import hashlib
import json
import os
import time
from urllib.parse import parse_qs

from muru import uploads


def application(environ, start_response):
    query = parse_qs(environ.get("QUERY_STRING", ""))

    if uploads.is_precheck(environ):
        with open(os.environ["PRECHECKS"], "a") as log:
            log.write(environ.get("HTTP_X_TAG", "") + "\\n")

        status = "403 Forbidden" if environ.get("HTTP_X_ALLOW") == "no" else "200 OK"
        start_response(status, [("Content-Length", "0")])
        return [b""]

    # A body the edge streams without a length is read to its end.

    if "CONTENT_LENGTH" in environ:
        length = int(environ["CONTENT_LENGTH"] or 0)
        body = environ["wsgi.input"].read(length) if length else b""
    else:
        body = environ["wsgi.input"].read()

    if "seconds" in query:
        time.sleep(float(query["seconds"][0]))

    files = []

    for upload in uploads.files(environ):
        saved = upload.save()

        with open(saved, "rb") as handle:
            content = handle.read()

        files.append(
            {
                "field": upload.field,
                "name": upload.name,
                "size": upload.size,
                "sha256": upload.sha256,
                "saved": saved,
                "length": len(content),
            }
        )

    answer = {
        "pid": os.getpid(),
        "max_body_size": environ.get("muru.max_body_size"),
        "content_length": environ.get("CONTENT_LENGTH"),
        "content_encoding": environ.get("HTTP_CONTENT_ENCODING"),
        "request_encoding": environ.get("muru.request_encoding"),
        "received_length": environ.get("muru.received_length"),
        "body": len(body),
        "digest": hashlib.sha256(body).hexdigest(),
        "files": files,
        "uploads_dir": os.environ.get("MURU_UPLOADS_DIR"),
        "padding": "x" * 4096,
    }
    payload = json.dumps(answer).encode()
    start_response(
        "200 OK", [("Content-Type", "application/json"), ("Content-Length", str(len(payload)))]
    )
    return [payload]
"""

RULES = """[tool.muru]
entrypoint = 'app:application'
max_body_size = '2KB'
timeouts = { request_deadline = '1s' }

[tool.muru.groups.reports]
paths = ['/reports/*']
processes = 1

[[tool.muru.static]]
path = '/assets'
dir = 'assets'

# A wider rule and a narrower one: a request takes each key from the
# first in rank that sets it.

[[tool.muru.requests]]
paths = ['/api']
max_body_size = '8KB'
timeouts = { request_deadline = '20s' }

[[tool.muru.requests]]
paths = ['/api/*/import']
max_body_size = '64KB'

[[tool.muru.requests]]
paths = ['/api/v1']
max_body_size = '16KB'

# One path alone, and one method of a path.

[[tool.muru.requests]]
paths = ['/only']
exact = true
max_body_size = '32KB'

[[tool.muru.requests]]
paths = ['/api/items']
match = { method = ['PUT'] }
max_body_size = '1KB'

[[tool.muru.requests]]
paths = ['/events', '/assets']
compression = { enabled = false }
response_headers = { set = { 'X-Rule' = 'events' } }

# A body sent without a length is refused unless a rule takes it.

[[tool.muru.requests]]
paths = ['/ingest']
chunked_body = 'stream'
max_body_size = '4KB'

# A body with a Content-Encoding is refused unless a rule has the edge
# decode it or pass it on as it was sent.

[[tool.muru.requests]]
paths = ['/packed']
request_encoding = 'decode'
max_body_size = '64KB'

[[tool.muru.requests]]
paths = ['/sealed']
request_encoding = 'pass'
"""

UPLOADS = """[tool.muru]
entrypoint = 'app:application'
max_body_size = '2KB'

[[tool.muru.requests]]
paths = ['/sites/*/*/deploys']
match = { method = ['POST'] }
upload = 'raw'
precheck = true
max_body_size = '1MB'

[[tool.muru.requests]]
paths = ['/bundles']
upload = 'raw'
request_encoding = 'decode'
max_body_size = '1MB'

[[tool.muru.requests]]
paths = ['/photos']
upload = 'multipart'
max_file_size = '64KB'
hash = ['sha256', 'sha1']
max_body_size = '1MB'
"""

BOUNDARY = "muru-test-boundary"


def project(tmp_path: Path, settings: str) -> Path:
    directory = tmp_path / "project"
    directory.mkdir()
    (directory / "app.py").write_text(APPLICATION)
    (directory / "pyproject.toml").write_text(settings)
    return directory


def request(
    port: int,
    method: str,
    path: str,
    body: bytes = b"",
    headers: dict[str, str] | None = None,
    chunked: bool = False,
) -> support.Response:
    """One request; with `chunked` the body goes without a Content-Length."""

    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=30)
    sent = iter([body]) if chunked else body or None

    try:
        connection.request(method, path, body=sent, headers=headers or {}, encode_chunked=chunked)
        raw = connection.getresponse()
        return support.Response(raw.status, raw.reason, raw.getheaders(), raw.read())
    finally:
        connection.close()


def test_a_request_takes_each_key_from_the_first_rule_in_rank_that_sets_it(
    tmp_path: Path,
) -> None:
    directory = project(tmp_path, RULES)
    (directory / "assets").mkdir()
    (directory / "assets" / "page.txt").write_text("static " * 1024)
    server = support.start(str(directory), workers=1, threads=2, chdir=None)

    try:
        port = server.port

        def limit(path: str, method: str = "POST") -> int:
            return int(json.loads(request(port, method, path).body)["max_body_size"])

        # The release's own value where no rule covers the path, a rule's
        # where one does, and the rule with more segments ahead of the
        # one with fewer. Between two of a length, neither of these
        # paths is under both, and a `*` is one segment, never none.

        assert limit("/") == 2048
        assert limit("/apiary") == 2048
        assert limit("/api") == 8192
        assert limit("/api/items") == 8192
        assert limit("/api/v1/items") == 16384
        assert limit("/api/v1/import") == 65536
        assert limit("/api/v1/import/csv") == 65536
        assert limit("/api/import") == 8192

        # An exact path covers that path alone, and a rule with a match
        # ranks ahead of a path alone.

        assert limit("/only") == 32768
        assert limit("/only/more") == 2048
        assert limit("/api/items", "PUT") == 1024

        # The edge enforces it, and the deadline comes from the only
        # rule over the path that sets one.

        assert request(port, "POST", "/api/v1/import", b"x" * 40_000).status == 200
        assert request(port, "POST", "/api/v1/items", b"x" * 40_000).status == 413
        assert request(port, "GET", "/?seconds=2").status == 504
        assert request(port, "GET", "/api/v1/import?seconds=2").status == 200

        # A body without a length is answered 411 before the
        # application is asked, unless a rule has the edge pass it on
        # as it arrives: then the application reads it to its end, with
        # no CONTENT_LENGTH, and the edge counts it against the limit.

        refused = request(port, "POST", "/api", b"x" * 100, chunked=True)
        assert refused.status == 411, refused.body
        assert b"chunked_body" in refused.body
        streamed = request(port, "POST", "/ingest", b"x" * 100, chunked=True)
        assert streamed.status == 200, streamed.body
        seen = json.loads(streamed.body)
        assert (seen["content_length"], seen["body"]) == (None, 100)
        assert request(port, "POST", "/ingest", b"x" * 100).status == 200
        assert request(port, "POST", "/ingest", b"x" * 5000, chunked=True).status == 413

        # A body with a Content-Encoding is answered 415 before the
        # application is asked, unless a rule has the edge decode it:
        # then the application reads the decoded body to its end, with
        # no CONTENT_LENGTH and no Content-Encoding, and is told what
        # the body was. A rule that passes it hands it on as sent.

        text = b"muru " * 2000
        packed = {
            "gzip": gzip.compress(text),
            "zstd": zstandard.ZstdCompressor().compress(text),
            "br": brotli.compress(text),
        }
        coded = {"Content-Encoding": "gzip"}
        refused = request(port, "POST", "/api", packed["gzip"], coded)
        assert refused.status == 415, refused.body
        assert b"unsupported_encoding" in refused.body
        assert refused.header("accept-encoding") == "identity"

        for coding, sent in packed.items():
            decoded = request(port, "POST", "/packed", sent, {"Content-Encoding": coding})
            assert decoded.status == 200, decoded.body
            seen = json.loads(decoded.body)
            assert seen["digest"] == hashlib.sha256(text).hexdigest(), coding
            assert (seen["content_length"], seen["content_encoding"]) == (None, None)
            assert (seen["request_encoding"], seen["received_length"]) == (coding, len(sent))

        chunked = request(port, "POST", "/packed", packed["gzip"], coded, chunked=True)
        assert chunked.status == 411, chunked.body
        plain = request(port, "POST", "/packed", text)
        assert json.loads(plain.body)["content_length"] == str(len(text))
        unknown = request(port, "POST", "/packed", text, {"Content-Encoding": "deflate"})
        assert unknown.status == 415
        assert unknown.header("accept-encoding") == "gzip, zstd, br"
        twice = request(port, "POST", "/packed", text, {"Content-Encoding": "gzip, br"})
        assert twice.status == 415

        # max_body_size bounds the decoded body, and a body that is not
        # what its Content-Encoding says is the client's mistake.

        bomb = request(port, "POST", "/packed", gzip.compress(bytes(1_000_000)), coded)
        assert bomb.status == 413, bomb.body
        corrupt = request(port, "POST", "/packed", packed["gzip"][:-20] + bytes(20), coded)
        assert corrupt.status == 400, corrupt.body
        assert b"encoding_malformed" in corrupt.body

        sealed = request(port, "POST", "/sealed", packed["gzip"], coded)
        seen = json.loads(sealed.body)
        assert (seen["content_length"], seen["content_encoding"]) == (
            str(len(packed["gzip"])),
            "gzip",
        )
        assert (seen["digest"], seen["request_encoding"]) == (
            hashlib.sha256(packed["gzip"]).hexdigest(),
            None,
        )

        # Compression and response headers, on the application's
        # responses and on the release's own files.

        accepts = {"Accept-Encoding": "gzip"}
        assert request(port, "GET", "/", headers=accepts).header("content-encoding") == "gzip"
        events = request(port, "GET", "/events", headers=accepts)
        assert events.header("content-encoding") is None
        assert events.header("x-rule") == "events"
        assert request(port, "GET", "/").header("x-rule") is None
        page = request(port, "GET", "/assets/page.txt", headers=accepts)
        assert page.status == 200
        assert page.header("content-encoding") is None
        assert page.header("x-rule") == "events"

        # A group's `*` is one segment too: the group takes what is
        # under /reports, and /reports itself is the default group's.

        def pid(path: str) -> int:
            return int(json.loads(request(port, "GET", path).body)["pid"])

        assert pid("/reports") == pid("/")
        assert pid("/reports/daily") != pid("/")
        assert pid("/reports/daily/pdf") == pid("/reports/daily")
    finally:
        server.stop()

    # The report names each rule with what it is for and what it sets.

    muructl = support.muructl_path()
    assert muructl is not None
    printed = subprocess.run(
        [str(muructl), "run", str(directory), "--print-config", "--python", sys.executable],
        capture_output=True,
        text=True,
        check=True,
    ).stdout

    for line in [
        "requests /api: max_body_size 8KB, request_deadline 20s.",
        "requests /only exact: max_body_size 32KB.",
        "requests /api/items method PUT: max_body_size 1KB.",
        "requests /events /assets: compression off, response_headers X-Rule.",
        "requests /ingest: max_body_size 4KB, chunked_body stream.",
        "requests /packed: max_body_size 64KB, request_encoding decode.",
        "requests /sealed: request_encoding pass.",
    ]:
        assert line in printed, f"{line!r} missing from:\n{printed}"


def test_what_is_no_rule_and_the_keys_mounts_and_groups_lost_are_refused(tmp_path: Path) -> None:
    muructl = support.muructl_path()
    if muructl is None:
        support.unavailable("muructl is not built (cargo build -p muructl)")

    directory = project(tmp_path, "")
    head = "[tool.muru]\nentrypoint = 'app:application'\n"

    for settings, wanted in [
        ("[[tool.muru.requests]]\nmax_body_size = '1MB'\n", "needs paths, match or both"),
        ("[[tool.muru.requests]]\npaths = ['/a']\n", "sets nothing"),
        (
            "[[tool.muru.requests]]\npaths = ['/a/**']\nmax_body_size = '1MB'\n",
            "one whole segment",
        ),
        (
            "[[tool.muru.requests]]\npaths = ['/a']\nmax_body_size = '1MB'\n"
            "[[tool.muru.requests]]\npaths = ['/a/']\nmax_body_size = '2MB'\n",
            "another rule asks the same of /a",
        ),
        ("[[tool.muru.requests]]\npaths = ['/a']\napp = 'other'\n", "unknown field `app`"),
        (
            "[tool.muru.mounts.up]\npath = '/up'\nentrypoint = 'app:application'\n"
            "max_body_size = '1MB'\n",
            "unknown field `max_body_size`",
        ),
        (
            "[tool.muru.groups.slow]\npaths = ['/slow']\nmax_body_size = '1MB'\n",
            "unknown field `max_body_size`",
        ),
        (
            "[tool.muru.groups.slow]\npaths = ['/slow']\ntimeouts = { request_deadline = '20s' }\n",
            "unknown key request_deadline",
        ),
        ("[tool.muru.groups.slow]\npaths = ['/slow/*.pdf']\n", "one whole segment"),
        (
            "[[tool.muru.requests]]\npaths = ['/a']\nchunked_body = 'buffer'\n",
            "chunked_body must be reject or stream",
        ),
        (
            "[[tool.muru.requests]]\npaths = ['/a']\nupload = 'raw'\nchunked_body = 'stream'\n",
            "chunked_body goes with no upload",
        ),
        (
            "[[tool.muru.requests]]\npaths = ['/a']\nrequest_encoding = 'gunzip'\n",
            "request_encoding must be reject, decode or pass",
        ),
    ]:
        (directory / "pyproject.toml").write_text(head + settings)
        checked = subprocess.run(
            [str(muructl), "run", str(directory), "--print-config", "--python", sys.executable],
            capture_output=True,
            text=True,
        )
        assert checked.returncode != 0, settings
        assert wanted in checked.stderr, f"{settings}: {checked.stderr}"


def form(files: list[tuple[str, str, bytes]]) -> tuple[bytes, dict[str, str]]:
    """A multipart/form-data body of (field, filename, content) files."""

    parts = [
        f'--{BOUNDARY}\r\nContent-Disposition: form-data; name="{name}"; '
        f'filename="{filename}"\r\nContent-Type: application/octet-stream\r\n\r\n'.encode()
        + content
        + b"\r\n"
        for name, filename, content in files
    ]
    body = b"".join(parts) + f"--{BOUNDARY}--\r\n".encode()
    return body, {"Content-Type": f"multipart/form-data; boundary={BOUNDARY}"}


def upload_and_check(port: int, data_dir: Path) -> None:
    """A raw upload with a precheck and a multipart one, received by the
    edge, read through `muru.uploads` and saved into the uploads
    directory."""

    archive = os.urandom(200_000)
    deploys = "/sites/acme/shop/deploys"
    prechecks = data_dir / "prechecks"

    # The precheck refuses a caller before any of the body is read.

    refused = request(port, "POST", deploys, archive, {"X-Allow": "no", "X-Tag": "refused"})
    assert refused.status == 403

    accepted = request(port, "POST", deploys, archive, {"X-Tag": "accepted"})
    assert accepted.status == 200, accepted.body
    seen = json.loads(accepted.body)
    assert prechecks.read_text().splitlines() == ["refused", "accepted"]

    # The application is handed a stored file with its digest, and an
    # empty body.

    (stored,) = seen["files"]
    assert seen["body"] == 0
    assert stored["size"] == len(archive)
    assert stored["sha256"] == hashlib.sha256(archive).hexdigest()

    uploads_dir = Path(seen["uploads_dir"])
    assert uploads_dir == data_dir / "uploads"
    assert Path(stored["saved"]).parent == uploads_dir
    assert Path(stored["saved"]).read_bytes() == archive

    # Only the path that asks has the larger body, and only its method
    # has the upload.

    assert request(port, "POST", "/other", archive).status == 413
    assert json.loads(request(port, "GET", deploys).body)["files"] == []

    # A multipart upload: each file stored, and one past the rule's
    # `max_file_size` refused at the edge.

    first, second = os.urandom(30_000), os.urandom(10_000)
    body, headers = form([("photo", "one.jpg", first), ("photo", "two.jpg", second)])
    photos = request(port, "POST", "/photos", body, headers)
    assert photos.status == 200, photos.body
    files = json.loads(photos.body)["files"]
    assert [entry["name"] for entry in files] == ["one.jpg", "two.jpg"]
    assert [entry["size"] for entry in files] == [len(first), len(second)]
    assert files[0]["sha256"] == hashlib.sha256(first).hexdigest()
    assert Path(files[1]["saved"]).read_bytes() == second
    assert Path(files[1]["saved"]).suffix == ".jpg"

    # An upload sent with a Content-Encoding the rule decodes: what is
    # stored, sized and hashed is the decoded file.

    bundle = b"bundle " * 50_000
    packed = request(port, "POST", "/bundles", gzip.compress(bundle), {"Content-Encoding": "gzip"})
    assert packed.status == 200, packed.body
    seen = json.loads(packed.body)
    (stored,) = seen["files"]
    assert stored["size"] == len(bundle)
    assert stored["sha256"] == hashlib.sha256(bundle).hexdigest()
    assert Path(stored["saved"]).read_bytes() == bundle
    assert seen["request_encoding"] == "gzip"
    refused = request(
        port,
        "POST",
        "/bundles",
        gzip.compress(bytes(4_000_000)),
        coded := {"Content-Encoding": "gzip"},
    )
    assert refused.status == 413, refused.body
    assert request(port, "POST", "/photos", b"x", coded).status == 415

    body, headers = form([("photo", "big.jpg", os.urandom(70_000))])
    too_large = request(port, "POST", "/photos", body, headers)
    assert too_large.status == 413
    assert b"upload_too_large" in too_large.body


def test_the_edge_receives_a_rules_uploads_under_a_development_run(tmp_path: Path) -> None:
    directory = project(tmp_path, UPLOADS)
    data_dir = tmp_path / "data"
    env = {"PRECHECKS": str(data_dir / "prechecks")}
    server = support.start(
        str(directory),
        workers=1,
        threads=2,
        chdir=None,
        args=["--data-dir", str(data_dir)],
        env=env,
    )

    try:
        upload_and_check(server.port, data_dir)
    finally:
        server.stop()

    # A quota the upload does not fit in refuses it with 507.

    small = support.start(
        str(directory),
        workers=1,
        threads=2,
        chdir=None,
        args=["--data-dir", str(data_dir), "--spool-quota", "64KB"],
        env=env,
    )

    try:
        full = request(small.port, "POST", "/sites/acme/shop/deploys", os.urandom(200_000))
        assert full.status == 507
        assert b"upload_spool_full" in full.body
    finally:
        small.stop()


def test_the_edge_receives_a_rules_uploads_under_serve(tmp_path: Path) -> None:
    directory = project(tmp_path, UPLOADS)
    data_dir = tmp_path / "data"
    data_dir.mkdir()
    serve = test_serve.start(
        tmp_path,
        "--chdir",
        str(directory),
        "--data-dir",
        str(data_dir),
        "--threads",
        "2",
        app=None,
        env={"PRECHECKS": str(data_dir / "prechecks")},
    )

    try:
        upload_and_check(serve.port, data_dir)

        # Bodies being received are spooled in the run directory, and
        # nothing is left there once the requests have ended.

        spool = serve.run_dir / "spool"
        assert spool.is_dir()
        assert [path for path in spool.rglob("*") if path.is_file()] == []
    finally:
        assert serve.stop() == 0
