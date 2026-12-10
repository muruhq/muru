"""One application serves without hosts; a second is refused where the
daemon answers no automatic names, and on a user daemon's loopback
listeners each is reached at APP.localhost (specification section 4.3)."""

from __future__ import annotations

import json
import sqlite3
import sys
from collections.abc import Iterator
from pathlib import Path

import pytest
from support.daemon import FACTORY, SHOP, Daemon, start_daemon

# The daemon's file with the automatic names turned off.

NO_NAMES = "\n[daemon]\nlocal_names = false\n"


@pytest.fixture
def daemon(tmp_path: Path) -> Iterator[Daemon]:
    """A daemon that answers no automatic names."""

    instance = start_daemon(tmp_path, config_extra=NO_NAMES)

    try:
        yield instance
    finally:
        instance.stop()


HOSTS = (
    "[host.shop]\nnames = ['shop.test']\n\n[[route]]\nhost = 'shop'\napp = 'shop'\n\n"
    "[host.other]\nnames = ['other.test']\n\n[[route]]\nhost = 'other'\napp = 'other'\n"
)


def release(app: str) -> str:
    """A declared first release of the shop project, for an application."""

    return (
        f"[app.{app}.release.r1]\nsource = '{SHOP}'\nentrypoint = 'shop.wsgi:application'\n"
        f"python = '{sys.executable}'\n"
    )


def deploy(daemon: Daemon, app: str, source: Path, *flags: str, check: bool = True) -> object:
    return daemon.muructl(
        "deploy", app, str(source), "--python", sys.executable, *flags, check=check
    )


def apply(daemon: Daemon, base: Path, text: str, *flags: str, check: bool = True) -> object:
    path = base / "site.toml"
    path.write_text(text)
    return daemon.muructl("apply", "-f", str(path), *flags, check=check)


def test_a_second_application_needs_hosts_or_hold(daemon: Daemon, tmp_path: Path) -> None:
    deploy(daemon, "shop", SHOP)
    assert daemon.request("/", host="anything").status == 200

    # A second application serving is refused before it starts, and the
    # plan says so too. The refusal carries the tables to paste.

    refused = deploy(daemon, "blog", FACTORY, check=False)
    assert refused.returncode == 1
    assert "every request goes to shop" in refused.stderr, refused.stderr
    assert '[host.blog]\nnames = ["blog.example.com"]' in refused.stderr, refused.stderr
    assert '[[route]]\nhost = "shop"\napp = "shop"' in refused.stderr, refused.stderr
    apps = json.loads(daemon.muructl("app", "list", "--json").stdout)["apps"]
    assert [app["name"] for app in apps if app.get("current_release")] == ["shop"], apps

    planned = deploy(daemon, "blog", FACTORY, "--dry-run", check=False)
    assert planned.returncode == 1 and "every request goes to shop" in planned.stdout, planned

    # Held it runs, and a promotion is refused in its turn.

    deploy(daemon, "blog", FACTORY, "--hold")
    assert daemon.request("/").status == 200
    promoted = daemon.muructl("rollout", "bluegreen", "blog@r1", check=False)
    assert promoted.returncode == 1 and "every request goes to shop" in promoted.stderr, promoted

    # An apply that would add a second serving application is refused, and
    # one that declares hosts for both is not; removing the hosts again is.

    second = "deployment = 'site'\n\n" + release("other")
    refused = apply(daemon, tmp_path, second, check=False)
    assert refused.returncode == 1 and "with no hosts declared" in refused.stdout, refused.stdout

    apply(daemon, tmp_path, second + HOSTS)
    assert daemon.request("/", host="shop.test").status == 200

    stripped = apply(daemon, tmp_path, second + release("third"), "--prune", check=False)
    assert stripped.returncode == 1 and "no hosts declared" in stripped.stdout, stripped.stdout


def test_several_serving_without_hosts_is_answered_421(tmp_path: Path) -> None:
    # Hosts let both applications serve; a store changed by hand then
    # leaves no hosts, which a restart reads.

    first = start_daemon(tmp_path, config_extra=NO_NAMES)

    try:
        apply(first, tmp_path, HOSTS + release("shop") + release("other"))
        assert first.request("/", host="other.test").status == 200
        before = first.snapshot_version()
    finally:
        first.stop(shutdown=False)

    with sqlite3.connect(tmp_path / "state" / "muru.sqlite") as store:
        store.execute("DELETE FROM routes")
        store.execute("DELETE FROM hosts")

    second = start_daemon(tmp_path, run_dir=first.run_dir, port=first.port, config_extra=NO_NAMES)

    try:
        # The edge keeps the first daemon's routing until the second has
        # taken over both hosts and sent its own.

        second.wait_for_snapshot_after(before)

        answered = second.request("/", host="shop.test")
        assert answered.status == 421, answered.body
        assert b"no_host" in answered.body
        assert b"shop" not in answered.body and b"other" not in answered.body

        assert "routing.no_host" in second.events()
        status = second.muructl("status").stdout
        assert "other, shop serve with no hosts declared" in status, status
    finally:
        second.stop()


def test_a_user_daemon_answers_each_application_at_its_own_name(tmp_path: Path) -> None:
    daemon = start_daemon(tmp_path)
    here = f"localhost:{daemon.port}"

    try:
        # One application takes every request, and its address is its
        # own name.

        first = deploy(daemon, "shop", SHOP)
        assert f"muru: shop is at http://shop.localhost:{daemon.port}/" in first.stderr, first
        assert daemon.request("/", host=here).status == 200
        hosts = daemon.muructl("host", "list").stdout
        assert "shop.localhost, *.shop.localhost [automatic]" in hosts, hosts

        # A second is not refused: each answers at its name and under
        # it, and a loopback name neither has is shown their addresses.

        second = deploy(daemon, "blog", FACTORY)
        assert f"muru: blog is at http://blog.localhost:{daemon.port}/" in second.stderr, second
        assert daemon.request("/", host="shop.localhost").status == 200
        assert daemon.request("/", host="api.blog.localhost").status == 200
        assert daemon.request("/", host="shop.localhost").body != (
            daemon.request("/", host="blog.localhost").body
        )

        listed = daemon.request("/", host=here)
        assert listed.status == 404 and b"no_application" in listed.body, listed.body
        assert f"shop: http://shop.localhost:{daemon.port}/".encode() in listed.body, listed.body
        assert f"blog: http://blog.localhost:{daemon.port}/".encode() in listed.body, listed.body
        assert daemon.request("/", host="shop.test").status == 421

        routes = daemon.muructl("route", "list").stdout
        assert any(
            line.split() == ["blog.localhost", "/", "blog", "[automatic]"]
            for line in routes.splitlines()
        ), routes
        assert "no hosts declared" not in daemon.muructl("status").stdout

        # A declared host keeps the names it claims, and the automatic
        # names stay beside it.

        apply(
            daemon,
            tmp_path,
            "[host.main]\nnames = ['shop.localhost', 'shop.test']\n\n"
            "[[route]]\nhost = 'main'\napp = 'blog'\n",
        )
        assert daemon.request("/", host="shop.localhost").body == (
            daemon.request("/", host="blog.localhost").body
        )
        assert daemon.request("/", host="api.shop.localhost").status == 200
        assert daemon.request("/", host=here).status == 421
    finally:
        daemon.stop()


def test_an_automatic_name_reaches_the_site_of_the_declared_host_that_serves_it(
    tmp_path: Path,
) -> None:
    # Issue 1278: a default host serves the shop with a static route
    # beside the application's. The application's own name reaches the
    # same site, by the host's routes and under its settings, and the
    # automatic host and routes are in no deployment.

    daemon = start_daemon(tmp_path)
    static = tmp_path / "static"
    static.mkdir()
    (static / "app.css").write_text("body { color: teal }\n")

    try:
        apply(
            daemon,
            tmp_path,
            release("shop") + "\n[app.shop.release.r1.groups.hot]\nmatch = { host = ['shop'] }\n"
            "\n[host.shop]\ndefault = true\n\n"
            f"[[route]]\nhost = 'shop'\npath = '/static/'\nstatic = '{static}'\n\n"
            "[[route]]\nhost = 'shop'\napp = 'shop'\n",
        )

        for name in ("127.0.0.1", "shop.localhost", "api.shop.localhost"):
            answered = daemon.request("/static/app.css", host=name)
            assert (answered.status, answered.body) == (200, b"body { color: teal }\n"), name
            assert daemon.request("/", host=name).status == 200, name

        hosts = [line.split() for line in daemon.muructl("host", "list").stdout.splitlines()]
        assert ["shop", "shop", "all", "(default)"] in hosts, hosts
        assert [
            "shop.localhost",
            "-",
            f"127.0.0.1:{daemon.port}",
            "shop.localhost,",
            "*.shop.localhost",
            "[automatic]",
        ] in hosts, hosts

        routes = [line.split() for line in daemon.muructl("route", "list").stdout.splitlines()]
        assert ["shop.localhost", "/", "-", "shop", "[automatic]"] in routes, routes
        assert ["shop.localhost", "/static/", "-", "static", str(static), "[automatic]"] in routes
        listed = json.loads(daemon.muructl("route", "list", "--json").stdout)["routes"]
        assert {route.get("deployment", "") for route in listed if route.get("automatic")} == {
            ""
        }, listed

        # Issue 1281: what names the declared host covers the automatic
        # host that is like it: a worker group for the host takes the
        # requests by the automatic name, and the host's access log
        # records are those of both.

        records = [
            json.loads(line)
            for line in daemon.muructl(
                "logs", "--access", "--json", "--host", "shop"
            ).stdout.splitlines()
        ]
        served = {(record["virtual_host"], record["group"]) for record in records if record["app"]}
        assert served == {("shop", "hot"), ("shop.localhost", "hot")}, served

        # The host's maintenance mode is the automatic name's too.

        daemon.muructl("maintenance", "on", "--host", "shop")
        assert daemon.request("/", host="shop.localhost").status == 503
        hosts = daemon.muructl("host", "list").stdout
        assert all("maintenance" in line for line in hosts.splitlines()[1:]), hosts
    finally:
        daemon.stop()
