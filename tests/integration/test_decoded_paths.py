"""URL paths are compared decoded (design specification section 4.5, ADR 0121).

A request's path is percent-decoded before a route, a mount or a worker
group is matched against it, and a path in the configuration is text,
compared as its UTF-8 bytes. So every spelling of a path reaches what the
plain one reaches, `/café` in a file matches `/caf%C3%A9` on the wire,
and SCRIPT_NAME and PATH_INFO (ASGI root_path and path) are the decoded
path in two parts. A path that decodes to a slash from an escape, a
backslash or a NUL is refused, and so is a `%` in a configuration path. A
trusted X-Forwarded-Prefix is decoded as the path is. One grouped test,
since each step needs the daemon, the release and the routes.
"""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

from support import server as support
from support.daemon import start_daemon
from support.upstream import Upstream

MOUNTED = support.ROOT / "tests" / "fixtures" / "projects" / "mounted"

PROXY = """
[proxy]
trusted = ["loopback"]
headers = ["x-forwarded-prefix"]
"""


def routes(legacy: Upstream) -> str:
    return f"""
[host.site]
names = ["site.test"]

[[route]]
host = "site"
path = "/"
app = "mounted"

[[route]]
host = "site"
path = "/app"
app = "mounted"
strip_prefix = "/app"

[[route]]
host = "site"
path = "/café"
app = "mounted"
strip_prefix = "/café"

[[route]]
host = "site"
path = "/a b"
app = "mounted"
strip_prefix = "/a b"

[upstream.legacy]
addresses = ["{legacy.address}"]

[[route]]
host = "site"
path = "/legacy/v1"
upstream = "legacy"
strip_prefix = "/legacy"
"""


def test_paths_are_compared_decoded(tmp_path: Path) -> None:
    (tmp_path / "daemon").mkdir()
    daemon = start_daemon(tmp_path / "daemon", config_extra=PROXY)
    legacy = Upstream("legacy")

    def seen(path: str, **headers: str) -> dict[str, Any]:
        response = daemon.request(path, host="site.test", headers=headers)
        assert response.status == 200, (path, response.body)
        report: dict[str, Any] = json.loads(response.body)
        return report

    def wsgi(path: str, **headers: str) -> tuple[str, str, str]:
        report = seen(path, **headers)
        return report["mount"], report["script_name"], report["path_info"]

    def asgi(path: str, **headers: str) -> tuple[str, str, str]:
        report = seen(path, **headers)
        return report["root_path"], report["path"], report["raw_path"]

    try:
        daemon.deploy("mounted", MOUNTED)
        config = tmp_path / "routes.toml"
        config.write_text(routes(legacy), encoding="utf-8")
        daemon.muructl("apply", "-f", str(config))

        # Every spelling of a path reaches the route the plain one does,
        # where an escape used to slip past it to the route at /.

        for path in ("/app/foo", "/ap%70/foo", "/%61pp/foo", "/%61%70%70/f%6Fo"):
            assert wsgi(path) == ("default", "/app", "/foo"), path

        # A mount and its worker group are matched the same way.

        assert wsgi("/app/%72eports/r") == ("reports", "/app/reports", "/r")
        assert seen("/app/%72eports/r")["group"] == "reports"

        # A path in the configuration is text: it matches its UTF-8 bytes
        # however the client escapes them. WSGI gets the bytes as Latin-1
        # and ASGI as UTF-8, with the raw path as the client spelled it.

        for path in ("/caf%C3%A9/menu", "/caf%c3%a9/menu", "/c%61f%C3%A9/menu"):
            assert wsgi(path) == ("default", "/cafÃ©", "/menu"), path

        assert wsgi("/caf%C3%A9") == ("default", "/cafÃ©", "")
        assert wsgi("/a%20b/x") == ("default", "/a b", "/x")
        assert asgi("/caf%c3%a9/%61sgi/x%20y") == (
            "/café/asgi",
            "/café/asgi/x y",
            "/caf%c3%a9/%61sgi/x%20y",
        )

        # A trusted prefix is decoded as the path is, so the path still
        # begins with the script name, and one with an encoded slash or a
        # dot segment is not a prefix.

        encoded = {"X-Forwarded-Prefix": "/p%20x"}
        assert wsgi("/app/foo", **encoded) == ("default", "/p x/app", "/foo")
        assert wsgi("/other", **encoded) == ("default", "/p x", "/other")
        assert asgi("/app/asgi/x", **{"X-Forwarded-Prefix": "/caf%C3%A9"}) == (
            "/café/app/asgi",
            "/café/app/asgi/x",
            "/caf%C3%A9/app/asgi/x",
        )

        for bad in ("/a%2Fb", "/a/../b", "/a%5Cb"):
            assert wsgi("/app/foo", **{"X-Forwarded-Prefix": bad}) == ("default", "/app", "/foo")

        # An upstream is sent the rest of the path as the client spelled
        # it, split where the stripped part's segments end.

        sent = seen("/leg%61cy/v1/caf%c3%a9?id=%2F")
        assert sent["path"] == "/v1/caf%c3%a9?id=%2F"
        assert sent["headers"]["x-forwarded-prefix"] == "/legacy"

        # What decoding would lose or hide is refused, whatever route the
        # path names.

        for path in ("/app/a%2Fb", "/app/a%2fb", "/app/a%5Cb", "/app/a%00", "/app/100%", "/%zz"):
            response = daemon.request(path, host="site.test")
            assert response.status == 400, (path, response.status)

        # A path in the configuration has no escapes: it is written as
        # the text it stands for.

        bad = tmp_path / "bad.toml"
        bad.write_text(
            '[host.site]\nnames = ["site.test"]\n\n'
            '[[route]]\nhost = "site"\npath = "/caf%C3%A9"\napp = "mounted"\n',
            encoding="utf-8",
        )
        refused = daemon.muructl("apply", "-f", str(bad), check=False)
        said = refused.stdout + refused.stderr
        assert refused.returncode != 0
        assert "write it decoded, /café" in said, said
    finally:
        legacy.stop()
        daemon.stop()
