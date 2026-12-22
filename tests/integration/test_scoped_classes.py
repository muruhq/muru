"""Client classes at three levels (design specification section 4.14, issue 1172).

A project defines the classes its worker groups and requests rules name,
for its own application. Each mode has a layer for the one application
that replaces a class by name or adds one: muru.local.toml under
`muructl run`, muru.serve.toml under `muructl serve`, and the
application's table under a daemon. The operator's classes are above
both: the serve file's under `serve`, the node's under a daemon, where
they are matched before routing.
"""

from __future__ import annotations

import json
import subprocess
import sys
import time
from collections.abc import Callable
from pathlib import Path

import test_serve
from support import server as support
from support.daemon import start_daemon

APP = """
import json

from muru import context


def application(environ, start_response):
    body = json.dumps(
        {"class": environ.get("muru.client_class"), "group": context().group}
    ).encode()
    start_response("200 OK", [("Content-Type", "application/json")])
    return [body]
"""


def write_project(directory: Path, name: str, crawlers: str, extra: str = "") -> Path:
    """A project whose own class `ai-crawler` is the agents of
    `crawlers`, with a group for the class and one for a class nothing
    in the project defines."""

    directory.mkdir(parents=True, exist_ok=True)
    (directory / "classapp.py").write_text(APP)
    (directory / "lists").mkdir(exist_ok=True)
    (directory / "lists" / "ai.txt").write_text(crawlers)
    (directory / "pyproject.toml").write_text(
        f"""[project]
name = '{name}'
version = '1.0.0'

[tool.muru]
entrypoint = 'classapp:application'

[[tool.muru.client_class]]
name = 'ai-crawler'
user_agent_list = 'lists/ai.txt'

[[tool.muru.client_class]]
name = 'partner'
headers = {{ 'X-Partner' = '^yes$' }}

[tool.muru.groups.crawlers]
match = {{ client_class = ['ai-crawler'] }}
processes = 1

[tool.muru.groups.verified]
match = {{ client_class = ['search-bot'] }}
processes = 1
{extra}"""
    )
    return directory


def eventually(check: Callable[[], bool], timeout: float = 15.0) -> bool:
    deadline = time.monotonic() + timeout

    while time.monotonic() < deadline:
        if check():
            return True

        time.sleep(0.2)

    return False


def test_a_run_classes_requests_by_the_project_and_muru_local_toml(tmp_path: Path) -> None:
    project = write_project(tmp_path / "shop", "shop", "GPTBot\n")
    (project / "local.txt").write_text("LocalBot\n")
    (project / "muru.local.toml").write_text(
        """[[client_class]]
name = 'partner'
user_agent_list = 'local.txt'

[[client_class]]
name = 'tester'
user_agent = ['TestAgent']
"""
    )

    muructl = support.muructl_path()
    assert muructl is not None
    printed = subprocess.run(
        [str(muructl), "run", str(project), "--print-config", "--python", sys.executable],
        capture_output=True,
        text=True,
        check=True,
    )
    assert "client class partner: matches user_agent_list (muru.local.toml)." in printed.stdout
    assert "client class ai-crawler: matches user_agent_list (the project)." in printed.stdout
    assert (
        "client class partner: the project's definition is replaced by muru.local.toml."
        in printed.stdout
    )

    server = support.start(None, chdir=project, workers=1)

    def seen(agent: str, headers: dict[str, str] | None = None) -> dict[str, str]:
        response = server.request("GET", "/", headers={"User-Agent": agent, **(headers or {})})
        assert response.status == 200, response.body
        report: dict[str, str] = json.loads(response.body)
        return report

    try:
        log = server.log()
        assert (
            "client class partner: the project's definition is replaced by muru.local.toml" in log
        )
        assert (
            "warning: client class search-bot is named by group verified, but no "
            "[[client_class]] defines it, so the group takes no requests for it" in log
        )

        # The project's class, with its list from the project, selects
        # the group; the local file's classes are tried first, and its
        # partner is the one that stands.

        assert seen("GPTBot/1.0") == {"class": "ai-crawler", "group": "crawlers"}
        assert seen("curl") == {"class": "default", "group": "default"}
        assert seen("TestAgent")["class"] == "tester"
        assert seen("LocalBot")["class"] == "partner"
        assert seen("curl", {"X-Partner": "yes"})["class"] == "default"

        # A list beside muru.local.toml is read again when it changes.

        (project / "local.txt").write_text("OtherBot\n")
        assert eventually(lambda: seen("OtherBot")["class"] == "partner")
        assert seen("LocalBot")["class"] == "default"
    finally:
        server.stop()


def test_a_serve_lays_the_serve_file_over_muru_serve_toml_over_the_project(
    tmp_path: Path,
) -> None:
    project = write_project(tmp_path / "shop", "shop", "GPTBot\n")
    (project / "muru.serve.toml").write_text(
        "[[client_class]]\nname = 'cdn-bot'\nheaders = { 'X-Bot-Score' = '^[0-9]$' }\n"
    )
    operator = tmp_path / "etc"
    operator.mkdir()
    (operator / "crawlers.txt").write_text("ClaudeBot\n")
    config = operator / "serve.toml"
    config.write_text("[[client_class]]\nname = 'ai-crawler'\nuser_agent_list = 'crawlers.txt'\n")

    serve = test_serve.start(tmp_path, "--chdir", str(project), "--config", str(config), app=None)

    def seen(agent: str, headers: dict[str, str] | None = None) -> dict[str, str]:
        status, body = serve.get("/", headers={"User-Agent": agent, **(headers or {})})
        assert status == 200, body
        report: dict[str, str] = json.loads(body)
        return report

    try:
        serve.wait_for(
            "client class ai-crawler: the project's definition is replaced by the serve file "
            f"{config}"
        )

        # The operator's list decides the class, for the project's group.

        assert seen("ClaudeBot") == {"class": "ai-crawler", "group": "crawlers"}
        assert seen("GPTBot")["class"] == "default"
        assert seen("curl", {"X-Bot-Score": "3"})["class"] == "cdn-bot"
        assert seen("curl", {"X-Partner": "yes"})["class"] == "partner"

        (operator / "crawlers.txt").write_text("Bytespider\n")
        assert eventually(lambda: seen("Bytespider")["class"] == "ai-crawler")
    finally:
        serve.stop()


def test_two_applications_on_a_daemon_each_have_their_own_class(tmp_path: Path) -> None:
    # The daemon's file defines one class for the node; each project
    # defines ai-crawler its own way, and the shop's file beside its
    # source later replaces the shop's.

    daemon = start_daemon(
        tmp_path,
        config_extra="\n[[client_class]]\nname = 'search-bot'\nuser_agent = ['Googlebot']\n",
    )
    python = ["--python", sys.executable]
    shop = write_project(tmp_path / "shop", "shop", "GPTBot\n")
    blog = write_project(
        tmp_path / "blog",
        "blog",
        "ClaudeBot\n",
        "\n[[tool.muru.client_class]]\nname = 'search-bot'\nuser_agent = ['Bingbot']\n",
    )
    site = tmp_path / "site.toml"
    site.write_text(
        f"""deployment = 'site'

[host.shop]
names = ['shop.test']
listeners = ['127.0.0.1:{daemon.port}']

[host.blog]
names = ['blog.test']
listeners = ['127.0.0.1:{daemon.port}']

[[route]]
host = 'shop'
app = 'shop'

[[route]]
host = 'blog'
app = 'blog'
"""
    )

    def seen(host: str, agent: str) -> dict[str, str]:
        response = daemon.request("/", host=f"{host}.test", headers={"User-Agent": agent})
        assert response.status == 200, response.body
        report: dict[str, str] = json.loads(response.body)
        return report

    try:
        plan = daemon.muructl("deploy", *python, "--dry-run", cwd=shop)
        assert "client class ai-crawler of shop: defined by the project" in plan.stdout, plan
        daemon.muructl("deploy", *python, cwd=shop)

        # The blog's own search-bot is replaced by the node's, which the
        # deploy says; nothing warns of the group that names it, since
        # the node defines it.

        deployed = daemon.muructl("deploy", *python, cwd=blog)
        assert (
            "client class search-bot of blog: the project's definition is replaced by the "
            "node's client class of that name" in deployed.stderr
        ), deployed
        assert "no [[client_class]] defines it" not in deployed.stderr
        daemon.muructl("apply", "-f", str(site))

        # One name, two meanings: each application's own rule classes its
        # requests, and the other's never does.

        assert seen("shop", "GPTBot") == {"class": "ai-crawler", "group": "crawlers"}
        assert seen("shop", "ClaudeBot") == {"class": "default", "group": "default"}
        assert seen("blog", "ClaudeBot") == {"class": "ai-crawler", "group": "crawlers"}
        assert seen("blog", "GPTBot") == {"class": "default", "group": "default"}

        # The node's class is matched first, for both.

        assert seen("shop", "Googlebot") == {"class": "search-bot", "group": "verified"}
        assert seen("blog", "Googlebot") == {"class": "search-bot", "group": "verified"}
        assert seen("blog", "Bingbot")["class"] == "default"

        # The class a request ends with is in the access log's record.

        assert eventually(lambda: " class=ai-crawler " in daemon.muructl("logs", "--access").stdout)

        # The shop's table on this node replaces its project's class, with
        # a list beside the file that is read again when it changes.

        (shop / "node.txt").write_text("PerplexityBot\n")
        (shop / "muru.deploy.toml").write_text(
            "[[app.shop.client_class]]\nname = 'ai-crawler'\nuser_agent_list = 'node.txt'\n"
        )
        again = daemon.muructl("deploy", *python, cwd=shop)
        assert (
            "client class ai-crawler of shop: the project's definition is replaced by "
            "[[app.shop.client_class]]" in again.stderr
        ), again
        assert eventually(lambda: seen("shop", "PerplexityBot")["class"] == "ai-crawler")
        assert seen("shop", "GPTBot")["class"] == "default"
        assert seen("blog", "ClaudeBot")["class"] == "ai-crawler"

        (shop / "node.txt").write_text("CCBot\n")
        assert eventually(lambda: seen("shop", "CCBot")["class"] == "ai-crawler")

        shown = daemon.muructl("release", "show", "shop@r2").stdout
        assert "client classes" in shown, shown
        assert "ai-crawler ([[app.shop.client_class]])" in shown, shown
        assert "partner (the project)" in shown, shown

        # A rate limit, a route and an overlay act before or outside one
        # application, so they cannot name a class only applications
        # define.

        limit = tmp_path / "limit.toml"
        limit.write_text(
            "deployment = 'limits'\n\n[rate_limit.slow]\nrate = '1/s'\n"
            "match = { client_class = ['ai-crawler'] }\n"
        )
        refused = daemon.muructl("apply", "-f", str(limit), check=False)
        assert refused.returncode != 0
        assert (
            "rate_limit slow: client class ai-crawler is defined only by the applications "
            "blog and shop; a rate limit can name only a node-wide class" in refused.stdout
        ), refused

        routed = tmp_path / "routed.toml"
        routed.write_text(
            site.read_text() + "\n[[route]]\nhost = 'shop'\npath = '/bots'\napp = 'shop'\n"
            "match = { client_class = ['partner'] }\n"
        )
        refused = daemon.muructl("apply", "-f", str(routed), check=False)
        assert refused.returncode != 0
        assert "a route can name only a node-wide class" in refused.stdout, refused
    finally:
        daemon.stop()


CLASS = "\n[[client_class]]\nname = '{name}'\nuser_agent = ['{agent}']\n"


def test_a_node_wide_class_added_and_taken_away_says_what_it_does(tmp_path: Path) -> None:
    # Issues 1424 and 1425: the check of the daemon's file, a reload and
    # an apply note an application's class that the node's replaces or
    # gives back, once, and warn of a group left with a class nothing
    # defines, which is an event and a row of the release for as long as
    # it is so.

    daemon = start_daemon(tmp_path, config_extra=CLASS.format(name="search-bot", agent="Googlebot"))
    config = tmp_path / "muru.toml"
    before = config.read_text()
    shop = write_project(tmp_path / "shop", "shop", "GPTBot\n")
    replaced = (
        "muru: note: client class ai-crawler of shop: the project's definition is replaced by "
        "the node's client class of that name"
    )
    restored = (
        "muru: note: client class ai-crawler of shop: the project's definition is in force "
        "again, as the node no longer defines a client class of that name"
    )
    missing = (
        "shop@r1: client class search-bot is named by group verified, but no [[client_class]] "
        "defines it, so the group takes no requests for it"
    )

    def recorded() -> list[str]:
        return [
            event["type"]
            for event in json.loads(daemon.muructl("events", "--json", "-n", "500").stdout)[
                "events"
            ]
            if event["type"].startswith("client_class.")
        ]

    try:
        daemon.muructl("deploy", "--python", sys.executable, cwd=shop)

        # The daemon's file: the check says what the reload then does, and
        # a second reload has nothing to say.

        config.write_text(before + CLASS.format(name="ai-crawler", agent="NodeBot"))
        checked = daemon.muructl("daemon", "config", "check", "--strict")
        assert replaced in checked.stderr, checked
        answer = json.loads(daemon.muructl("daemon", "config", "check", "--json").stdout)
        assert answer["notes"] == [replaced.removeprefix("muru: note: ")], answer
        assert answer["warnings"] == []

        assert replaced in daemon.muructl("daemon", "reload").stderr
        again = daemon.muructl("daemon", "reload")
        assert "ai-crawler" not in again.stdout + again.stderr, again

        config.write_text(before)
        assert restored in daemon.muructl("daemon", "reload").stderr
        assert recorded() == []

        # The store holds neither the file's class nor the project's, and
        # is sound (issue 1433).

        sound = subprocess.run(
            [
                str(support.muructl_path()),
                "doctor",
                "store",
                "--state-dir",
                str(tmp_path / "state"),
            ],
            capture_output=True,
            text=True,
        )
        assert sound.returncode == 0, sound

        # An applied class: the dry run says what the apply then does.

        node = tmp_path / "node.toml"
        node.write_text("deployment = 'node'\n" + CLASS.format(name="ai-crawler", agent="NodeBot"))

        for options in (["--dry-run"], []):
            applied = daemon.muructl("apply", "-f", str(node), *options, check=False)
            assert replaced.removeprefix("muru: note: ") in applied.stdout + applied.stderr, applied

        node.write_text("deployment = 'node'\n")
        pruned = daemon.muructl("apply", "-f", str(node), "--prune")
        assert restored.removeprefix("muru: note: ") in pruned.stdout + pruned.stderr, pruned

        # The class the group verified names, taken away.

        config.write_text(before.replace("'search-bot'", "'other-bot'"))
        checked = daemon.muructl("daemon", "config", "check", "--strict", check=False)
        assert checked.returncode == 1 and f"muru: warning: {missing}" in checked.stderr, checked
        assert recorded() == []
        assert f"muru: warning: {missing}" in daemon.muructl("daemon", "reload").stderr
        assert eventually(lambda: recorded() == ["client_class.undefined"]), recorded()

        row = "search-bot (not defined; named by group verified)"
        shown = daemon.muructl("release", "show", "shop@r1").stdout
        assert row in shown and "ai-crawler (the project)" in shown, shown

        # A daemon that starts again finds nothing new. The class defined
        # again, in an applied file, ends it.

        extra = config.read_text().split("\n", 2)[2]
        daemon.stop(shutdown=False)
        daemon = start_daemon(tmp_path, daemon.run_dir, daemon.port, config_extra=extra)
        assert row in daemon.muructl("release", "show", "shop@r1").stdout
        time.sleep(3)
        assert recorded() == ["client_class.undefined"]

        node.write_text(
            "deployment = 'node'\n" + CLASS.format(name="search-bot", agent="Googlebot")
        )
        daemon.muructl("apply", "-f", str(node))
        assert eventually(
            lambda: recorded() == ["client_class.undefined", "client_class.resolved"]
        ), recorded()
        assert "not defined" not in daemon.muructl("release", "show", "shop@r1").stdout

        # An apply that takes away a class that a requests rule names
        # warns as the reload did. One that a worker group of another
        # deployment names is not removed.

        blog = write_project(
            tmp_path / "blog",
            "blog",
            "ClaudeBot\n",
            "\n[[tool.muru.requests]]\npaths = ['/feed']\n"
            "match = { client_class = ['fetcher'] }\nmax_body_size = '1MB'\n",
        )
        search = node.read_text()
        node.write_text(search + CLASS.format(name="fetcher", agent="FeedBot"))
        daemon.muructl("apply", "-f", str(node))
        deployed = daemon.muructl("deploy", "--python", sys.executable, cwd=blog)
        assert "defines it" not in deployed.stderr, deployed

        node.write_text(search)
        pruned = daemon.muructl("apply", "-f", str(node), "--prune")
        said = pruned.stdout + pruned.stderr
        assert "warning: blog@r1: client class fetcher is named by the requests rule" in said, said
        assert "so the rule applies to no request for it" in said, said

        node.write_text("deployment = 'node'\n")
        refused = daemon.muructl("apply", "-f", str(node), "--prune", check=False)
        assert refused.returncode == 1
        assert "client_class search-bot is not removed: " in refused.stdout + refused.stderr

        # With no daemon to ask, the check is of the file alone.

        config.write_text(before + CLASS.format(name="ai-crawler", agent="NodeBot"))
        daemon.stop()
        where = {
            "--config": config,
            "--state-dir": tmp_path / "state",
            "--run-dir": daemon.run_dir,
            "--log-dir": tmp_path / "logs",
        }
        alone = subprocess.run(
            [str(support.muructl_path()), "daemon", "config", "check"]
            + [str(item) for pair in where.items() for item in pair],
            capture_output=True,
            text=True,
        )
        assert alone.returncode == 0 and "is valid" in alone.stdout, alone
        assert "note" not in alone.stderr, alone
    finally:
        daemon.stop()
