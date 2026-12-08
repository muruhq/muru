"""Rewrite rules (design specification section 4.23).

A project's ``[[tool.muru.rewrite]]`` and a route's ``rewrite`` send a
request for one path to another, or answer it with a redirect, before
any handler runs. A rewritten request keeps its method and its body, is
the client's own (``muru.subrequest`` is absent), says whose rule sent
it on under ``muru.rewritten_by`` and what the client asked for under
``muru.original_*``, and is subject to the body settings of the path it
lands on. A redirect's status comes from ``redirect`` and ``method``,
and a release's redirect is to a path under its mount point. One access
log entry names the rule.
"""

from __future__ import annotations

import http.client
import json
import sys
from pathlib import Path

from support import server as support
from support.daemon import start_daemon

APPLICATION = """
import json

import muru


def application(environ, start_response):
    length = int(environ.get("CONTENT_LENGTH") or 0)
    body = environ["wsgi.input"].read(length) if length else b""
    report = {
        key: value
        for key, value in environ.items()
        if key.startswith("muru.original_")
        or key in ("muru.rewritten_by", "muru.subrequest", "REQUEST_METHOD")
        or key in ("SCRIPT_NAME", "PATH_INFO", "QUERY_STRING")
    }
    report["body"] = body.decode("latin-1")
    report["is_subrequest"] = muru.is_subrequest(environ)
    payload = json.dumps(report).encode()
    start_response(
        "200 OK", [("Content-Type", "application/json"), ("Content-Length", str(len(payload)))]
    )
    return [payload]
"""

PROJECT = """[tool.muru]
entrypoint = 'app:application'
max_body_size = '1MB'

[[tool.muru.static]]
path = '/assets'
dir = 'assets'

[[tool.muru.requests]]
paths = ['/small']
max_body_size = '16B'

# The first rule that matches is the one used: the redirect of one
# legacy path is ahead of the alias that would cover it.

[[tool.muru.rewrite]]
from = '/p/legacy'
to = '/posts/first'
redirect = 'permanent'

[[tool.muru.rewrite]]
from = '/p/{id}'
to = '/posts/{id}'

[[tool.muru.rewrite]]
from = '/find/{term}'
to = '/search?q={term}'
query = 'merge'

[[tool.muru.rewrite]]
from = '/tiny/{rest...}'
to = '/small/{rest...}'

[[tool.muru.rewrite]]
from = '/shell/{rest...}'
to = '/assets/shell.html'
query = 'drop'

[[tool.muru.rewrite]]
from = '/blog/{rest...}'
to = '/news/{rest...}'
redirect = 'temporary'

[[tool.muru.rewrite]]
from = '/checkout/old'
to = '/checkout'
redirect = 'temporary'
method = 'get'
query = 'drop'

[[tool.muru.rewrite]]
from = '/gone/{rest...}'
to = 'https://archive.example.com/{rest...}'
redirect = 'permanent'
method = 'get'
"""


def project(tmp_path: Path, settings: str = PROJECT) -> Path:
    directory = tmp_path / "project"
    directory.mkdir()
    (directory / "app.py").write_text(APPLICATION)
    (directory / "pyproject.toml").write_text(settings)
    (directory / "assets").mkdir()
    (directory / "assets" / "shell.html").write_text("<p>shell</p>")
    return directory


def request(
    port: int,
    method: str,
    path: str,
    body: bytes = b"",
    headers: dict[str, str] | None = None,
) -> support.Response:
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=30)

    try:
        connection.request(method, path, body=body or None, headers=headers or {})
        raw = connection.getresponse()
        return support.Response(raw.status, raw.reason, raw.getheaders(), raw.read())
    finally:
        connection.close()


def test_a_project_s_rules_rewrite_and_redirect_under_a_development_run(tmp_path: Path) -> None:
    server = support.start(str(project(tmp_path)), workers=1, threads=2, chdir=None)

    try:
        port = server.port
        server.mark_log()

        # A rewrite keeps the method and the body, and says what the
        # client asked for; the request is the client's own.

        response = request(port, "POST", "/p/7?draft=1", b"kept body", {"Host": "blog.test"})
        assert response.status == 200, response.body
        report = json.loads(response.body)
        assert report == {
            "REQUEST_METHOD": "POST",
            "SCRIPT_NAME": "",
            "PATH_INFO": "/posts/7",
            "QUERY_STRING": "draft=1",
            "muru.rewritten_by": "project",
            "muru.original_method": "POST",
            "muru.original_path": "/p/7",
            "muru.original_query": "draft=1",
            "muru.original_host": "blog.test",
            "body": "kept body",
            "is_subrequest": False,
        }

        # One access log entry, as the client asked, naming the rule.

        assert server.wait_for_log("rewrites=")
        line = next(line for line in server.log_since_mark().splitlines() if "rewrites=" in line)
        assert "POST /p/7?draft=1" in line
        assert 'rewrites="project /p/{id} -> /posts/7"' in line

        # A path no rule matches is served as it is: a template is the
        # whole path, and a capture is one segment.

        plain = json.loads(request(port, "GET", "/p/7/edit").body)
        assert plain["PATH_INFO"] == "/p/7/edit"
        assert "muru.rewritten_by" not in plain and "muru.original_path" not in plain

        # A capture goes on as the client spelled it, and the paths
        # the application reads are decoded as PATH_INFO is.

        spelled = json.loads(request(port, "GET", "/p/a%20b%3Fc").body)
        assert spelled["PATH_INFO"] == "/posts/a b?c"
        assert spelled["muru.original_path"] == "/p/a b?c"

        # A query of the rule's own, with the client's merged after it.

        found = json.loads(request(port, "GET", "/find/tea%26cake?page=2").body)
        assert found["PATH_INFO"] == "/search"
        assert found["QUERY_STRING"] == "q=tea%26cake&page=2"

        # The body settings are those of the path the request lands on.

        assert request(port, "POST", "/tiny/x", b"x" * 16).status == 200
        refused = request(port, "POST", "/tiny/x", b"x" * 17)
        assert refused.status == 413, refused.body
        assert request(port, "POST", "/p/7", b"x" * 17).status == 200

        # A static entry is a target, here with the client's query dropped.

        shell = request(port, "GET", "/shell/any/page?tab=2")
        assert shell.status == 200 and shell.body == b"<p>shell</p>"

        # Each redirect status: temporary or permanent, with the method
        # kept or made a GET. The application is not called.

        kept = request(port, "POST", "/blog/2026/launch?x=1", b"body")
        assert (kept.status, kept.header("Location")) == (307, "/news/2026/launch?x=1")
        assert kept.body == b""
        lasting = request(port, "GET", "/p/legacy")
        assert (lasting.status, lasting.header("Location")) == (308, "/posts/first")
        again = request(port, "POST", "/checkout/old?step=2", b"body")
        assert (again.status, again.header("Location")) == (302, "/checkout")
        elsewhere = request(port, "GET", "/gone/2019/notes?x=1")
        assert elsewhere.status == 301
        assert elsewhere.header("Location") == "https://archive.example.com/2019/notes?x=1"

        assert server.wait_for_log('rewrites="project /gone/{rest...} -> ')
    finally:
        server.stop()


def test_rules_that_cannot_be_read_are_refused(tmp_path: Path) -> None:
    cases = {
        "from = '/a/{id}'\nto = '/b/{other}'": "other",
        "from = '/a/{rest...}/more'\nto = '/b'": "rest",
        "from = '/a'\nto = '/b'\nmethod = 'get'": "method is for a redirect",
        "from = '/a'\nto = 'https://example.com/b'": "only a redirect can go to",
        "from = '/a'\nto = '/b?x=1'": "query",
    }

    for index, (rule, message) in enumerate(cases.items()):
        (tmp_path / str(index)).mkdir()
        directory = project(
            tmp_path / str(index),
            f"[tool.muru]\nentrypoint = 'app:application'\n\n[[tool.muru.rewrite]]\n{rule}\n",
        )

        try:
            server = support.start(str(directory), workers=1, threads=1, chdir=None)
        except RuntimeError as error:
            assert message in str(error), (rule, str(error))
        else:
            server.stop()
            raise AssertionError(f"accepted: {rule}")


def test_a_route_s_rules_come_before_the_release_s_under_a_daemon(tmp_path: Path) -> None:
    source = project(tmp_path)
    base = tmp_path / "daemon"
    base.mkdir()
    daemon = start_daemon(base)

    try:
        config = tmp_path / "site.toml"
        config.write_text(
            f"""[app.blog.release.r1]
source = '{source}'
python = '{sys.executable}'
processes = 1

[host.site]
names = ['site.test']
default = true

[[route]]
host = 'site'
path = '/journal/'
app = 'blog'
strip_prefix = '/journal'

[[route]]
host = 'site'
path = '/hidden/'
app = 'blog'
internal = true
strip_prefix = '/hidden'

[[route]]
host = 'site'
path = '/'
static = '{source / "assets"}'
rewrite = [
    {{ from = '/old/{{rest...}}', to = '/journal/{{rest...}}' }},
    {{ from = '/secret/{{rest...}}', to = '/hidden/{{rest...}}' }},
    {{ from = '/moved/{{rest...}}', to = '/journal/{{rest...}}', redirect = 'permanent' }},
]
"""
        )
        applied = daemon.muructl("apply", "-f", str(config), check=False)
        assert applied.returncode == 0, applied.stdout + applied.stderr
        daemon.wait_for_routing("blog")
        headers = {"Host": "site.test"}

        # A route's rule sends the request to another route of the host,
        # whose settings apply, the mount point it strips among them.

        report = json.loads(request(daemon.port, "POST", "/old/about?x=1", b"b", headers).body)
        assert report["SCRIPT_NAME"] == "/journal"
        assert report["PATH_INFO"] == "/about"
        assert report["QUERY_STRING"] == "x=1"
        assert report["muru.rewritten_by"] == "route"
        assert report["muru.original_path"] == "/old/about"
        assert report["muru.original_method"] == "POST"
        assert report["body"] == "b"
        assert "muru.subrequest" not in report

        # Both levels: the route's rule first, then the release's on the
        # path under its mount point, which is the level reported.

        both = json.loads(request(daemon.port, "GET", "/old/p/7", headers=headers).body)
        assert both["SCRIPT_NAME"] == "/journal"
        assert both["PATH_INFO"] == "/posts/7"
        assert both["muru.rewritten_by"] == "project"
        assert both["muru.original_path"] == "/old/p/7"

        # The release's rules match the path it sees, wherever it is
        # mounted, and its redirect is to a path under the mount point.

        own = json.loads(request(daemon.port, "GET", "/journal/p/7", headers=headers).body)
        assert own["PATH_INFO"] == "/posts/7" and own["muru.original_path"] == "/journal/p/7"
        moved = request(daemon.port, "GET", "/journal/blog/a?x=1", headers=headers)
        assert (moved.status, moved.header("Location")) == (307, "/journal/news/a?x=1")

        # A route's rule reaches an internal route, which a client cannot.

        assert request(daemon.port, "GET", "/hidden/x", headers=headers).status == 404
        opened = request(daemon.port, "GET", "/secret/x", headers=headers)
        assert opened.status == 200, opened.body
        assert json.loads(opened.body)["SCRIPT_NAME"] == "/hidden"

        # A route's redirect is to the path as written.

        sent = request(daemon.port, "GET", "/moved/a", headers=headers)
        assert (sent.status, sent.header("Location")) == (308, "/journal/a")

        # A rule a route cannot take is refused when applied.

        bad = tmp_path / "bad.toml"
        bad.write_text(
            config.read_text().replace("to = '/hidden/{rest...}'", "to = '/hidden/{nothing}'")
        )
        refused = daemon.muructl("apply", "-f", str(bad), check=False)
        assert refused.returncode != 0
        assert "nothing" in refused.stdout + refused.stderr
    finally:
        daemon.stop()
