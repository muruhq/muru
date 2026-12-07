"""Virtual hosts and TLS in the daemon (design specification sections 4.3 to 4.5).

Hosts and routes are declared in files and applied; the edge selects the
host by name (exact, wildcard, the default host, else 421), the longest
route prefix selects the application, TLS listeners pick each host's
certificate by SNI, and a changed certificate file takes effect with the
next apply that touches the host. A restarted daemon takes every listener
back.
"""

from __future__ import annotations

import ipaddress
import json
import shutil
import subprocess
import sys
import tomllib
from collections.abc import Iterator
from pathlib import Path
from typing import Any

import pytest
from support import server as support
from support.daemon import FACTORY, SHOP, Daemon, start_daemon

APPS = support.ROOT / "tests" / "fixtures" / "apps"
OPENSSL = shutil.which("openssl")


def is_address(name: str) -> bool:
    """Whether `name` is an IP address rather than a host name."""

    try:
        ipaddress.ip_address(name)
    except ValueError:
        return False

    return True


def certificate(directory: Path, name: str, *names: str) -> tuple[Path, Path]:
    """A self-signed certificate for `names` (host names or IP addresses), as PEM files."""

    if OPENSSL is None:
        support.unavailable("openssl is not installed")
    cert = directory / f"{name}.pem"
    key = directory / f"{name}-key.pem"
    alternatives = ",".join(
        f"IP:{candidate}" if is_address(candidate) else f"DNS:{candidate}" for candidate in names
    )

    subprocess.run(
        [
            OPENSSL,
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:prime256v1",
            "-nodes",
            "-days",
            "2",
            "-subj",
            f"/CN={names[0]}",
            "-addext",
            f"subjectAltName={alternatives}",
            "-keyout",
            str(key),
            "-out",
            str(cert),
        ],
        check=True,
        capture_output=True,
    )

    return cert, key


def release(app: str, source: Path, **settings: object) -> str:
    lines = [f"[app.{app}.release.r1]", f"source = '{source}'", f"python = '{sys.executable}'"]
    for key, value in settings.items():
        lines.append(f"{key} = '{value}'" if isinstance(value, str) else f"{key} = {value}")

    return "\n".join(lines) + "\n\n"


APPLICATIONS = (
    release("shop", SHOP)
    + release("factory", FACTORY, interface="wsgi")
    + release("echo", APPS, entrypoint="plain_wsgi:application")
)


def hosts_file(directory: Path, cert: Path, key: Path) -> Path:
    """Three applications, three hosts (one with TLS) and their routes.

    The shop host routes by prefix, the echo host has the certificate and
    reports its environ, and the other host is the default.
    """

    path = directory / "hosts.toml"
    path.write_text(
        APPLICATIONS
        + f"""[host.shop]
names = ["shop.test", "*.shop.test"]

[host.echo]
names = ["echo.test", "*.echo.test"]
tls = {{ certificate = "{cert.name}", key = "{key.name}" }}

[host.other]
names = ["other.test"]
default = true

[[route]]
host = "shop"
app = "shop"

[[route]]
host = "shop"
path = "/factory"
app = "factory"

[[route]]
host = "echo"
app = "echo"

[[route]]
host = "other"
app = "factory"
"""
    )

    return path


@pytest.fixture
def daemon(tmp_path: Path) -> Iterator[Daemon]:
    """A daemon with a plain listener and a TLS listener, which answers
    only the hosts declared."""

    plain, secure = support.free_port(), support.free_port()
    instance = start_daemon(
        tmp_path,
        listeners=[(plain, False), (secure, True)],
        config_extra="\n[daemon]\nlocal_names = false\n",
    )

    try:
        yield instance
    finally:
        instance.stop()


def apply(daemon: Daemon, path: Path, *arguments: str) -> subprocess.CompletedProcess[str]:
    return daemon.muructl("apply", "-f", str(path), *arguments, check=False)


def environ_of(response: support.Response) -> dict[str, Any]:
    assert response.status == 200, response.body
    environ: dict[str, Any] = json.loads(response.body)["environ"]
    return environ


def test_hosts_select_the_application_and_the_default_host_takes_the_rest(
    daemon: Daemon, tmp_path: Path
) -> None:
    cert, key = certificate(tmp_path, "echo", "echo.test", "*.echo.test")
    applied = apply(daemon, hosts_file(tmp_path, cert, key))
    assert applied.returncode == 0, applied.stdout + applied.stderr
    actions = [line.split()[0] for line in applied.stdout.splitlines()[1:]]
    assert actions.count("create-host") == 3 and actions.count("create-route") == 4

    # The shop host takes shop.test and any single label under it, its
    # /factory prefix goes to the factory application (on a segment
    # boundary), and the default host answers names no host claims.

    shop = daemon.request("/", host="shop.test")
    assert shop.status == 200 and json.loads(shop.body)["app"] == "shop"
    assert json.loads(daemon.request("/", host="EU.shop.test:1234").body)["app"] == "shop"
    assert "created_in" in json.loads(daemon.request("/factory/x", host="shop.test").body)
    assert json.loads(daemon.request("/factoryish", host="shop.test").body)["app"] == "shop"
    assert "created_in" in json.loads(daemon.request("/", host="other.test").body)
    assert "created_in" in json.loads(daemon.request("/", host="nobody.test").body)

    # SERVER_NAME is the name the request matched with.

    assert environ_of(daemon.request("/info", host="echo.test"))["SERVER_NAME"] == "echo.test"
    assert environ_of(daemon.request("/info", host="X.echo.test:9"))["SERVER_NAME"] == "x.echo.test"
    assert environ_of(daemon.request("/info", host="echo.test"))["HTTP_HOST"] == "echo.test"

    listing = daemon.muructl("host", "list").stdout
    assert "echo.test, *.echo.test" in listing and "(default)" in listing
    assert "/factory" in daemon.muructl("route", "list").stdout


def test_without_a_default_host_unknown_names_get_421_and_no_route_404(
    daemon: Daemon, tmp_path: Path
) -> None:
    config = tmp_path / "hosts.toml"
    config.write_text(
        release("shop", SHOP)
        + """[host.shop]
names = ["shop.test"]

[[route]]
host = "shop"
app = "shop"
"""
    )
    assert apply(daemon, config).returncode == 0
    assert daemon.request("/", host="shop.test").status == 200

    refused = daemon.request("/", host="nobody.test")
    assert refused.status == 421 and b"misdirected" in refused.body
    assert daemon.request("/").status == 421, "no Host header matches no host either"

    config.write_text(
        release("shop", SHOP)
        + """[host.shop]
names = ["shop.test"]

[[route]]
host = "shop"
path = "/app"
app = "shop"
"""
    )
    changed = apply(daemon, config, "--prune")
    assert changed.returncode == 0, changed.stdout + changed.stderr
    assert "remove-route" in changed.stdout, "the root route is pruned"
    assert daemon.request("/app/x", host="shop.test").status == 200
    missing = daemon.request("/elsewhere", host="shop.test")
    assert missing.status == 404 and b"no_route" in missing.body


def test_tls_listener_picks_the_certificate_by_name_and_redirects_when_asked(
    daemon: Daemon, tmp_path: Path
) -> None:
    cert, key = certificate(tmp_path, "echo", "echo.test", "*.echo.test", "127.0.0.1")
    config = hosts_file(tmp_path, cert, key)
    assert apply(daemon, config).returncode == 0
    secure = daemon.https_port
    assert secure is not None

    environ = environ_of(daemon.request("/info", host="echo.test", port=secure, cafile=cert))
    assert environ["wsgi.url_scheme"] == "https"
    assert environ["muru.tls"]["server_name"] == "echo.test"
    assert environ["SERVER_PORT"] == str(secure)
    wildcard = daemon.request("/info", host="eu.echo.test", port=secure, cafile=cert)
    assert wildcard.status == 200

    # A connection by IP address sends no name, and is given the default
    # certificate, here the only one loaded.

    by_address = daemon.request(
        "/info", host="echo.test", port=secure, cafile=cert, server_hostname="127.0.0.1"
    )
    assert environ_of(by_address)["muru.tls"]["server_name"] == ""

    # The shop host has no certificate; the only one loaded is offered,
    # and the client refuses it for the wrong name.

    with pytest.raises(OSError):
        daemon.request("/", host="shop.test", port=secure, cafile=cert)

    # A host that insists on HTTPS redirects plain requests to the TLS
    # listener, keeping the host and the target.

    config.write_text(
        config.read_text().replace(
            "[host.echo]\n", "[host.echo]\nhttps_redirect = true\ncanonical = 'echo.test'\n"
        )
    )
    redirected = apply(daemon, config)
    assert redirected.returncode == 0, redirected.stdout + redirected.stderr
    assert "update-host" in redirected.stdout
    response = daemon.request("/info?x=1", host="echo.test")
    assert response.status == 307
    headers = {name.lower(): value for name, value in response.headers}
    assert headers["location"] == f"https://echo.test:{secure}/info?x=1"
    assert daemon.request("/", host="shop.test").status == 200, "other hosts are not redirected"

    # Asked to be permanent, the redirect is a 308 to the same place
    # (issue 1239).

    config.write_text(
        config.read_text().replace("https_redirect = true", "https_redirect = 'permanent'")
    )
    permanent = apply(daemon, config)
    assert permanent.returncode == 0, permanent.stdout + permanent.stderr
    response = daemon.request("/info?x=1", host="echo.test")
    assert response.status == 308
    headers = {name.lower(): value for name, value in response.headers}
    assert headers["location"] == f"https://echo.test:{secure}/info?x=1"

    # A host naming the address a connection arrives on is given it when
    # the client names no host, ahead of the first host's certificate.

    local_cert, local_key = certificate(tmp_path, "local", "127.0.0.1")
    config.write_text(
        config.read_text()
        + f"""
[host.local]
names = ["127.0.0.1"]
tls = {{ certificate = "{local_cert.name}", key = "{local_key.name}" }}

[[route]]
host = "local"
app = "echo"
"""
    )
    assert apply(daemon, config).returncode == 0
    by_address = daemon.request(
        "/info", host="127.0.0.1", port=secure, cafile=local_cert, server_hostname="127.0.0.1"
    )
    assert environ_of(by_address)["muru.tls"]["server_name"] == ""


def test_a_replaced_certificate_is_served_once_the_host_is_applied_again(
    daemon: Daemon, tmp_path: Path
) -> None:
    cert, key = certificate(tmp_path, "echo", "echo.test")
    config = hosts_file(tmp_path, cert, key)
    assert apply(daemon, config).returncode == 0
    secure = daemon.https_port
    assert secure is not None
    assert daemon.request("/", host="echo.test", port=secure, cafile=cert).status == 200

    stale = tmp_path / "stale.pem"
    stale.write_bytes(cert.read_bytes())
    certificate(tmp_path, "echo", "echo.test")
    assert cert.read_bytes() != stale.read_bytes()
    assert daemon.request("/", host="echo.test", port=secure, cafile=stale).status == 200

    # An apply that changes the host pushes a snapshot with the new file.

    config.write_text(
        config.read_text().replace(
            "[host.echo]\n", "[host.echo]\nuse_canonical_name = true\ncanonical = 'echo.test'\n"
        )
    )
    reapplied = apply(daemon, config)
    assert reapplied.returncode == 0, reapplied.stdout + reapplied.stderr
    assert daemon.request("/", host="echo.test", port=secure, cafile=cert).status == 200
    with pytest.raises(OSError):
        daemon.request("/", host="echo.test", port=secure, cafile=stale)


def test_a_replaced_certificate_is_served_after_a_reload_or_an_unchanged_apply(
    daemon: Daemon, tmp_path: Path
) -> None:
    cert, key = certificate(tmp_path, "echo", "echo.test")
    config = hosts_file(tmp_path, cert, key)
    assert apply(daemon, config).returncode == 0
    secure = daemon.https_port
    assert secure is not None
    assert daemon.request("/", host="echo.test", port=secure, cafile=cert).status == 200

    # A reload reads the files again and sends the edge the new pair.

    stale = tmp_path / "stale.pem"
    stale.write_bytes(cert.read_bytes())
    certificate(tmp_path, "echo", "echo.test")
    assert cert.read_bytes() != stale.read_bytes()
    reloaded = daemon.muructl("daemon", "reload").stdout
    assert "changed the hosts' certificates (echo renewed; the edge has them)" in reloaded, reloaded
    assert daemon.request("/", host="echo.test", port=secure, cafile=cert).status == 200
    with pytest.raises(OSError):
        daemon.request("/", host="echo.test", port=secure, cafile=stale)

    # So does applying the same file again, which changes nothing else.

    stale.write_bytes(cert.read_bytes())
    certificate(tmp_path, "echo", "echo.test")
    reapplied = apply(daemon, config)
    assert reapplied.returncode == 0, reapplied.stdout + reapplied.stderr
    assert "muru: certificates of echo renewed; the edge has them" in reapplied.stdout
    assert daemon.request("/", host="echo.test", port=secure, cafile=cert).status == 200
    with pytest.raises(OSError):
        daemon.request("/", host="echo.test", port=secure, cafile=stale)

    # A key that does not go with its certificate leaves the host on the
    # certificate it has, and the reload says so.

    _other_cert, other_key = certificate(tmp_path, "other", "other.test")
    key.write_bytes(other_key.read_bytes())
    reloaded = daemon.muructl("daemon", "reload").stdout
    assert "host echo keeps its certificate (" in reloaded, reloaded
    assert "do not go together" in reloaded
    assert daemon.request("/", host="echo.test", port=secure, cafile=cert).status == 200
    assert "certificate.unreadable" in daemon.events()


def test_export_round_trips_hosts_and_routes_and_prune_removes_them(
    daemon: Daemon, tmp_path: Path
) -> None:
    cert, key = certificate(tmp_path, "echo", "echo.test", "*.echo.test")
    config = hosts_file(tmp_path, cert, key)
    assert apply(daemon, config).returncode == 0

    exported = daemon.muructl("deployment", "export").stdout
    document = tomllib.loads(exported)
    assert sorted(document["host"]) == ["echo", "other", "shop"]
    assert document["host"]["echo"]["tls"]["certificate"] == str(cert)
    assert len(document["route"]) == 4
    (tmp_path / "export.toml").write_text(exported)
    again = apply(daemon, tmp_path / "export.toml")
    assert again.stdout.strip() == "muru: no changes (10 objects as declared)", again.stdout

    # One application's export carries only its routes and their hosts.

    only_shop = tomllib.loads(daemon.muructl("deployment", "export", "--app", "shop").stdout)
    assert list(only_shop["host"]) == ["shop"]
    assert [route["app"] for route in only_shop["route"]] == ["shop"]

    # Pruning the hosts is refused while several applications serve.

    config.write_text(APPLICATIONS)
    refused = apply(daemon, config, "--prune=default")
    assert refused.returncode == 1 and "no hosts declared" in refused.stdout, refused.stdout

    # With one application left to serve, pruning removes routes, then
    # hosts, and the edge goes back to serving everything.

    # The file's objects are default's, which a prune reaches by name
    # (issue 1222), and the shop, which a file declared there, stays in
    # it when the file comes to declare the shop alone.

    config.write_text(release("shop", SHOP))
    refused = apply(daemon, config, "--prune")
    assert refused.returncode == 1, refused.stdout
    assert "--prune would remove from the deployment default: " in refused.stdout, refused.stdout
    assert "or say --prune=default" in refused.stdout, refused.stdout
    pruned = apply(daemon, config, "--prune=default")
    assert pruned.returncode == 0, pruned.stdout + pruned.stderr
    actions = [
        line.split()[0]
        for line in pruned.stdout.splitlines()
        if "remove-route" in line or "remove-host" in line
    ]
    assert actions == ["remove-route"] * 4 + ["remove-host"] * 3
    assert daemon.muructl("host", "list").stdout.strip() == "no virtual hosts"
    assert daemon.request("/", host="anything.test").status == 200


def test_invalid_hosts_and_routes_are_refused_together(daemon: Daemon, tmp_path: Path) -> None:
    config = tmp_path / "hosts.toml"
    config.write_text(
        release("shop", SHOP)
        + """[host.shop]
names = ["shop.test", "bad/name"]
tls = { certificate = "missing.pem", key = "missing-key.pem" }
use_canonical_name = true

[host.twin]
names = ["Shop.Test"]
default = true

[host.empty]

[host.another]
default = true

[[route]]
host = "nowhere"
path = "relative"
app = "ghost"

[[route]]
host = "shop"
app = "shop"

[[route]]
host = "shop"
app = "shop"
"""
    )
    refused = apply(daemon, config)
    assert refused.returncode == 1
    errors = refused.stdout

    for expected in [
        'host shop: "bad/name" is not a host name',
        "host shop: ",
        "missing.pem",
        "host shop: use_canonical_name needs a canonical name",
        "host twin: shop.test is also a name of host shop",
        "host empty has no names and is not the default",
        "more than one host is the default",
        "route nowhere relative: the path must start with /",
        "route nowhere relative: no host named nowhere",
        "route nowhere relative: no application named ghost",
        "route shop / is declared twice",
    ]:
        assert expected in errors, f"{expected!r} missing from:\n{errors}"

    assert daemon.muructl("host", "list").stdout.strip() == "no virtual hosts"
    assert daemon.releases() == []


def test_https_redirect_without_a_tls_listener_serves_the_request(tmp_path: Path) -> None:
    plain = start_daemon(tmp_path)

    try:
        config = tmp_path / "hosts.toml"
        config.write_text(
            release("shop", SHOP)
            + """[host.shop]
names = ["shop.test"]
https_redirect = true

[[route]]
host = "shop"
app = "shop"
"""
        )
        applied = apply(plain, config)
        assert applied.returncode == 0, applied.stdout + applied.stderr
        assert plain.request("/", host="shop.test").status == 200
    finally:
        plain.stop()


def test_a_restarted_daemon_takes_both_listeners_back(tmp_path: Path) -> None:
    plain, secure = support.free_port(), support.free_port()
    first = start_daemon(tmp_path, listeners=[(plain, False), (secure, True)])

    try:
        cert, key = certificate(tmp_path, "echo", "echo.test")
        assert apply(first, hosts_file(tmp_path, cert, key)).returncode == 0
        assert first.request("/", host="echo.test", port=secure, cafile=cert).status == 200
        first.stop(shutdown=False)

        second = start_daemon(
            tmp_path, run_dir=first.run_dir, listeners=[(plain, False), (secure, True)]
        )

        try:
            assert "re-adopted the edge" in second.log()
            status = second.muructl("status").stdout
            assert f"https://127.0.0.1:{secure}" in status
            assert f"http://127.0.0.1:{plain}" in status
            assert second.request("/", host="echo.test").status == 200
            assert second.request("/", host="echo.test", port=secure, cafile=cert).status == 200
        finally:
            second.stop()
    finally:
        if first.process.poll() is None:
            first.stop()


def test_a_restarted_daemon_serves_on_the_listeners_its_file_names(tmp_path: Path) -> None:
    # Issue 930: an edge re-adopted after a detach kept the listeners it
    # was started with, whatever the new daemon's file said, until a
    # reload. A start reads the file as a reload does.

    old, new = support.free_port(), support.free_port()
    first = start_daemon(tmp_path, listeners=[(old, False)])

    try:
        first.deploy("shop", SHOP)
        assert first.get("/").status == 200
        first.stop(shutdown=False)

        second = start_daemon(tmp_path, run_dir=first.run_dir, listeners=[(new, False)])

        try:
            # Issue 952: the admin socket answers while the daemon restores
            # what the first left, and until the edge is replaced status
            # names the old edge and its listeners, which still serve. The
            # daemon is not ready until then, so the test waits for it.

            log = second.wait_for_log(" replaced by pid ")
            assert "re-adopted the edge" in log
            assert " replaced by pid " in log, log
            status = second.muructl("status").stdout
            assert f"http://127.0.0.1:{new}" in status, status
            assert f"http://127.0.0.1:{old}" not in status, status
            assert second.request("/", port=new).status == 200
            assert "edge.replaced" in second.events()
        finally:
            second.stop()
    finally:
        if first.process.poll() is None:
            first.stop()


def test_a_certificate_is_named_as_an_entry_of_the_store(tmp_path: Path) -> None:
    """Issue 1195: a listener's and a host's `tls` name entries of the
    daemon's certificate store. A user daemon's listener naming
    `certs:localhost` serves the development certificate, which carries
    each application's automatic names, so HTTPS works with no host
    declared."""

    plain, secure = support.free_port(), support.free_port()
    caroot = tmp_path / "caroot"
    caroot.mkdir()
    daemon = start_daemon(
        tmp_path,
        listeners=[(plain, False), (secure, "certs:localhost")],
        env={"CAROOT": str(caroot)},
    )
    store = tmp_path / "state" / "certs"
    issued = store / "localhost.pem"

    try:
        # One application and nothing declared: its own name is covered,
        # and so is a name under it.

        daemon.deploy("shop", SHOP)

        for name in ("shop.localhost", "api.shop.localhost", "localhost"):
            answered = daemon.request("/", host=name, port=secure, cafile=issued)
            assert answered.status == 200, name

        opened = daemon.muructl("open", "shop", "--print").stdout.strip()
        assert opened == f"https://shop.localhost:{secure}/", opened

        # A second application's names are added, and the edge is given
        # the certificate that carries them.

        daemon.deploy("blog", FACTORY)
        assert daemon.request("/", host="blog.localhost", port=secure, cafile=issued).status == 200
        assert daemon.request("/", host="shop.localhost", port=secure, cafile=issued).status == 200
        assert "certificate.issued" in daemon.events()

        # A host names an entry too, and its certificate is served for
        # its names in place of the listener's.

        cert, _ = certificate(store, "shop-test", "shop.test")
        config = tmp_path / "hosts.toml"
        config.write_text(
            '[host.shop]\nnames = ["shop.test"]\ntls = "certs:shop-test"\n\n'
            '[[route]]\nhost = "shop"\napp = "shop"\n'
        )
        assert apply(daemon, config).returncode == 0
        assert daemon.request("/", host="shop.test", port=secure, cafile=cert).status == 200
        assert daemon.request("/", host="blog.localhost", port=secure, cafile=issued).status == 200

        # The reference is shown and exported as it was given.

        listed = json.loads(daemon.muructl("host", "list", "--json").stdout)["hosts"]
        assert {host["name"]: host.get("certificate") for host in listed}["shop"] == (
            "certs:shop-test"
        )
        exported = daemon.muructl("deployment", "export", "default").stdout
        assert 'tls = "certs:shop-test"' in exported

        # An entry that is not there is refused, as a missing file is.

        config.write_text('[host.shop]\nnames = ["shop.test"]\ntls = "certs:missing"\n')
        refused = apply(daemon, config)
        assert refused.returncode == 1, refused.stdout
        assert "has no certificate missing" in refused.stdout, refused.stdout

        # Issue 1196: muructl cert works on the daemon's store. The list
        # says what each certificate is and what names it; a pair put
        # in the directory by hand counts as added.

        def listed_certificates() -> dict[str, dict[str, Any]]:
            answer = json.loads(daemon.muructl("cert", "list", "--json").stdout)
            assert answer["directory"] == str(store)
            return {entry["name"]: entry for entry in answer["certificates"]}

        entries = listed_certificates()
        assert entries["localhost"]["kind"] == "managed"
        assert entries["localhost"]["used_by"] == [f"listener 127.0.0.1:{secure}", "muructl run"]
        assert "blog.localhost" in entries["localhost"]["names"]
        assert entries["shop-test"]["kind"] == "added"
        assert entries["shop-test"]["used_by"] == ["host shop"]

        refused = daemon.muructl("cert", "remove", "shop-test", check=False)
        assert refused.returncode == 1
        assert "is named by host shop" in refused.stderr, refused.stderr
        reserved = daemon.muructl("cert", "create", "localhost", "--name", "a.test", check=False)
        assert reserved.returncode == 1

        # An entry is created, named by a host, and created again with
        # another name, which the edge is given as a renewed certificate.

        created = daemon.muructl("cert", "create", "blog-test", "--name", "blog.test")
        assert created.returncode == 0, created.stderr
        assert "self-signed" in created.stdout, created.stdout
        config.write_text(
            '[host.blog]\nnames = ["blog.test", "www.blog.test"]\ntls = "certs:blog-test"\n\n'
            '[[route]]\nhost = "blog"\napp = "blog"\n'
        )
        assert apply(daemon, config).returncode == 0
        again = daemon.muructl(
            "cert", "create", "blog-test", "--name", "blog.test", "--name", "www.blog.test"
        )
        assert again.returncode == 0, again.stderr
        assert "the edge has the certificate of blog" in again.stdout, again.stdout
        blog = store / "blog-test.pem"
        assert daemon.request("/", host="www.blog.test", port=secure, cafile=blog).status == 200

        shown = daemon.muructl("cert", "show", "blog-test").stdout
        assert "kind         created" in shown, shown
        assert "used by      host blog" in shown, shown

        # A created entry is not added over, and one nothing names goes.

        over = daemon.muructl(
            "cert",
            "add",
            "blog-test",
            "--certificate",
            str(blog),
            "--key",
            str(store / "blog-test-key.pem"),
            check=False,
        )
        assert over.returncode == 1, over.stdout
        added = daemon.muructl(
            "cert",
            "add",
            "copy",
            "--certificate",
            str(blog),
            "--key",
            str(store / "blog-test-key.pem"),
        )
        assert added.returncode == 0, added.stderr
        assert listed_certificates()["copy"]["kind"] == "added"
        assert daemon.muructl("cert", "remove", "copy").returncode == 0
        assert "copy" not in listed_certificates()
    finally:
        daemon.stop()
