"""A development run's tunnel (design specification section 13.17):
`muructl run --tunnel` starts a tunnel agent, serves it a loopback
listener of its own behind a gate that entry links open, tells the
application its public address, and starts the agent again when it
exits. And a named tunnel (section 13.18): a daemon's tunnel listener
and a serve's tunnel, whose agent is given the tunnel's token and sends
its requests to a Unix socket Muru makes. The agent here is a stand-in,
so no test reaches Cloudflare."""

from __future__ import annotations

import hashlib
import http.client
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import threading
import time
import urllib.request
from pathlib import Path

import pytest
from support import server as support
from support.daemon import SHOP, start_daemon
from test_serve import start as start_serve

FAKE = support.ROOT / "tests" / "support" / "fake_cloudflared.py"


def project(tmp_path: Path, table: str = "") -> tuple[Path, Path]:
    """A project whose tunnel agent is the stand-in, and the directory
    the stand-in writes its state to."""

    directory = tmp_path / "project"
    directory.mkdir()
    shutil.copy(support.FIXTURES / "plain_wsgi.py", directory)

    agent = directory / "agent"
    agent.write_text(f'#!/bin/sh\nexec "{sys.executable}" "{FAKE}" "$@"\n')
    agent.chmod(0o755)

    (directory / "muru.toml").write_text(
        f'entrypoint = "plain_wsgi:application"\n\n[run.tunnel]\ncommand = "./agent"\n{table}'
    )
    return directory, tmp_path / "state"


def start(
    directory: Path, state: Path, mode: str = "ready", args: tuple[str, ...] = ()
) -> support.Server:
    return support.start(
        None,
        workers=1,
        chdir=directory,
        args=["--tunnel", *args],
        env={
            "FAKE_CLOUDFLARED_STATE": str(state),
            "FAKE_CLOUDFLARED_MODE": mode,
            # What a shell may hold for a cloudflared of its own.
            "TUNNEL_HELLO_WORLD": "true",
            "TUNNEL_LOGLEVEL": "info",
        },
    )


def through(
    state: Path,
    method: str,
    path: str,
    cookie: str | None = None,
    headers: dict[str, str] | None = None,
) -> tuple[int, dict[str, str], bytes]:
    """Make a request as a visitor to the tunnel's public address would."""

    port = int((state / "port").read_text())
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=30)

    try:
        headers = {**(headers or {}), **({"Cookie": cookie} if cookie else {})}
        connection.request(method, path, headers=headers)
        response = connection.getresponse()
        found = {name.lower(): value for name, value in response.getheaders()}
        return response.status, found, response.read()
    finally:
        connection.close()


def entry_path(line: str) -> str:
    """The path and query of the entry link a line carries."""

    link = line[line.index("https://") :].split()[0]
    return link[link.index("/_muru/") :]


def muructl(server: support.Server, *arguments: str) -> subprocess.CompletedProcess[str]:
    path = support.muructl_path()
    assert path is not None
    return subprocess.run(
        [str(path), *arguments, "--socket", str(server.admin_socket())],
        capture_output=True,
        text=True,
        check=False,
        timeout=60,
    )


def wait_for(found, timeout: float = 30.0):  # type: ignore[no-untyped-def]
    deadline = time.monotonic() + timeout

    while True:
        value = found()

        if value or time.monotonic() > deadline:
            return value

        time.sleep(0.1)


def test_a_run_s_tunnel_is_gated_named_to_the_application_and_restarted(tmp_path: Path) -> None:
    directory, state = project(tmp_path, 'open_paths = ["/echo"]\n')
    server = start(directory, state)

    try:
        log = server.log()
        assert "tunnel https://fake-1.trycloudflare.com" in log, log
        assert "open to link holders and /echo" in log, log

        # The agent is started for a quick tunnel to a loopback listener
        # that is not the one the run was told to bind.

        arguments = json.loads((state / "args.json").read_text())
        assert arguments[:2] == ["tunnel", "--no-autoupdate"], arguments
        origin = arguments[arguments.index("--url") + 1]
        assert origin.startswith("http://127.0.0.1:"), origin
        assert origin != f"http://127.0.0.1:{server.port}"

        # No configuration file of the machine's and no variable of the
        # run's environment sends it anywhere else (issue 1335).

        assert arguments[arguments.index("--config") + 1] == "/dev/null", arguments
        assert json.loads((state / "env.json").read_text()) == ["TUNNEL_LOGLEVEL"]

        # Without the cookie the tunnel serves nothing of the application
        # or of Muru's own pages, and an open path is served to anyone.

        status, headers, body = through(state, "GET", "/")
        assert status == 403, body
        assert "set-cookie" not in headers
        assert through(state, "GET", "/_muru/toolbar/")[0] == 403
        assert through(state, "POST", "/echo")[0] == 200
        assert server.request("GET", "/").status == 200

        # An entry link works once: it sets the cookie and sends the
        # visitor to the site.

        line = next(line for line in log.splitlines() if "tunnel entry link" in line)
        enter = entry_path(line)
        status, headers, _ = through(state, "GET", enter)
        assert status == 303, headers
        assert headers["location"] == "/"
        cookie = headers["set-cookie"]
        assert cookie.startswith("muru_tunnel="), cookie
        assert all(part in cookie for part in ("HttpOnly", "Secure", "SameSite=Lax")), cookie
        pair = cookie.split(";", 1)[0]
        assert through(state, "GET", enter)[0] == 403

        # With the cookie the application answers, and sees the visitor's
        # address, the public name and scheme, and not the gate's cookie.

        status, _, body = through(state, "GET", "/info", cookie=f"{pair}; mine=1")
        assert status == 200, body
        environ = json.loads(body)["environ"]
        assert environ["REMOTE_ADDR"] == "203.0.113.7", environ
        assert environ["wsgi.url_scheme"] == "https"
        assert environ["HTTP_HOST"] == "fake-1.trycloudflare.com"
        assert environ["HTTP_COOKIE"] == "mine=1"

        status, _, body = through(state, "GET", "/env?name=MURU_TUNNEL_URL", cookie=pair)
        assert json.loads(body)["value"] == "https://fake-1.trycloudflare.com", body

        # muructl preview mints further links, and status tells the
        # tunnel's state with no token in it.

        printed = muructl(server, "preview", "--print")
        assert printed.returncode == 0, printed.stderr
        minted = entry_path(printed.stdout)
        assert through(state, "GET", minted)[0] == 303

        shown = muructl(server, "status", "--json")
        assert shown.returncode == 0, shown.stderr
        tunnel = json.loads(shown.stdout)["tunnel"]
        assert tunnel["url"] == "https://fake-1.trycloudflare.com", tunnel
        assert tunnel["state"] == "up"
        assert tunnel["access"] == "link"
        assert "token" not in shown.stdout

        # Leaving takes the cookie away.

        status, headers, _ = through(state, "GET", "/_muru/tunnel/leave", cookie=pair)
        assert status == 200
        assert "Max-Age=0" in headers["set-cookie"], headers

        # The access log and the metrics tell the tunnel's requests apart,
        # and no token is written down.

        assert server.wait_for_log("reason=tunnel_entered"), server.log()
        log = server.log()
        assert "reason=tunnel_private tunnel=203.0.113.7" in log, log
        assert "reason=tunnel_link_invalid" in log, log
        assert "token=***" in log, log
        assert minted.split("token=")[1] not in log

        def dashboard(path: str) -> str:
            address = f"http://127.0.0.1:{server.dashboard_port}{path}"

            with urllib.request.urlopen(address, timeout=30) as response:
                return str(response.read().decode())

        front = dashboard("/")
        assert "tunnel https://fake-1.trycloudflare.com" in front
        assert 'title="Through the tunnel, from 203.0.113.7">tunnel</span>' in front
        assert "token=" not in front.replace("token=***", "")
        metrics = dashboard("/metrics")

        assert 'muru_tunnel_gate_total{outcome="entered"} 2' in metrics, metrics
        assert 'muru_tunnel_gate_total{outcome="entry_refused"} 1' in metrics, metrics
        assert re.search(
            r'muru_tunnel_requests_total\{app="[^"]+",listener="tunnel",status="2xx"\}', metrics
        ), metrics

        # When the agent dies it is started again, and the tunnel's new
        # name reaches the application in a new release.

        os.kill(int((state / "pid").read_text()), signal.SIGKILL)
        assert server.wait_for_log("tunnel https://fake-2.trycloudflare.com", timeout=30)
        assert server.wait_for_log("the tunnel's address changed", timeout=30), server.log()

        def renamed() -> bool:
            status, _, body = through(state, "GET", "/env?name=MURU_TUNNEL_URL", cookie=pair)
            return status == 200 and b"fake-2" in body

        assert wait_for(renamed), server.log()
        assert (state / "starts").read_text().count("\n") == 2
    finally:
        server.stop()

    # Stopping the run stops the agent.

    pid = int((state / "pid").read_text())

    def gone() -> bool:
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            return True

        return False

    assert wait_for(gone, timeout=10), f"the agent (pid {pid}) outlived the run"


def enter(server: support.Server, state: Path) -> str:
    """Use the run's first entry link, and give the gate's cookie."""

    line = next(line for line in server.log().splitlines() if "tunnel entry link" in line)
    status, headers, _ = through(state, "GET", entry_path(line))
    assert status == 303, headers
    return headers["set-cookie"].split(";", 1)[0]


def test_an_open_tunnel_gives_entry_links_for_the_toolbar(tmp_path: Path) -> None:
    # Issue 1329: under open access anyone is served the application,
    # and with the toolbar on an entry link gives a browser the toolbar.

    directory, state = project(tmp_path, 'access = "open"\n')
    server = start(directory, state, args=("--toolbar",))
    script = "/_muru/toolbar/toolbar.js"

    try:
        log = server.log()
        assert "open to anyone who has the address" in log, log
        assert "tunnel entry link for the toolbar, one use, valid 10m" in log, log

        status, _, body = through(state, "GET", "/page")
        assert status == 200
        assert b"/_muru/toolbar/" not in body, body
        assert through(state, "GET", script)[0] == 403

        cookie = enter(server, state)
        same_origin = {"Sec-Fetch-Site": "same-origin"}
        status, _, body = through(state, "GET", "/page", cookie=cookie)
        assert status == 200
        assert b"/_muru/toolbar/toolbar.js" in body, body
        assert through(state, "GET", script, cookie=cookie, headers=same_origin)[0] == 200
    finally:
        server.stop()


def test_the_toolbar_is_served_through_the_tunnel_to_a_browser_that_entered(
    tmp_path: Path,
) -> None:
    # Issue 1329: the toolbar's Host check takes the tunnel's name, on
    # the tunnel's listener alone and for a request with the gate's
    # cookie, and a visitor to an open path gets no toolbar.

    directory, state = project(tmp_path, 'open_paths = ["/page"]\n')
    server = start(directory, state, args=("--toolbar",))
    script = "/_muru/toolbar/toolbar.js"

    try:
        cookie = enter(server, state)
        same_origin = {"Sec-Fetch-Site": "same-origin"}

        status, headers, body = through(state, "GET", "/page", cookie=cookie)
        assert status == 200
        assert b"/_muru/toolbar/toolbar.js" in body, body

        status, headers, body = through(state, "GET", script, cookie=cookie, headers=same_origin)
        assert status == 200, body
        assert headers["content-type"].startswith("text/javascript"), headers

        # A page's own fetch of its records works too, and another
        # site's page is still refused.

        status, _, body = through(
            state, "GET", "/_muru/toolbar/history", cookie=cookie, headers=same_origin
        )
        assert status == 200, body
        cross = {"Sec-Fetch-Site": "cross-site"}
        assert through(state, "GET", script, cookie=cookie, headers=cross)[0] == 403

        # Without the cookie the script is the gate's to refuse, and an
        # open path's page has no toolbar.

        status, _, body = through(state, "GET", script)
        assert status == 403
        assert b"private" in body, body
        status, _, body = through(state, "GET", "/page")
        assert status == 200
        assert b"/_muru/toolbar/" not in body, body

        # The tunnel's name is answered on the tunnel's listener alone,
        # and no other name is answered there.

        name = {"Host": "fake-1.trycloudflare.com"}
        assert server.request("GET", script, headers=name).status == 403
        assert server.request("GET", script).status == 200

        origin = json.loads((state / "args.json").read_text())
        port = int(origin[origin.index("--url") + 1].rsplit(":", 1)[1])
        direct = http.client.HTTPConnection("127.0.0.1", port, timeout=30)

        try:
            direct.request("GET", script, headers={"Cookie": cookie, "Host": "other.example"})
            response = direct.getresponse()
            response.read()
            assert response.status == 403
        finally:
            direct.close()

        # The check follows the tunnel's name when the agent starts again.

        os.kill(int((state / "pid").read_text()), signal.SIGKILL)
        assert server.wait_for_log("tunnel https://fake-2.trycloudflare.com", timeout=30)

        def served() -> bool:
            try:
                found = through(state, "GET", script, cookie=cookie, headers=same_origin)
            except OSError:
                return False

            return found[0] == 200

        assert wait_for(served), server.log()
    finally:
        server.stop()


def test_a_run_fails_when_its_tunnel_does_not_start(tmp_path: Path) -> None:
    directory, state = project(tmp_path)

    with pytest.raises(RuntimeError) as failure:
        start(directory, state, mode="exit")

    report = str(failure.value)
    assert "provisioning failed with status 429" in report, report
    assert "Cloudflare is limiting new quick tunnels from this address" in report, report
    assert "serving plain_wsgi" not in report, report

    # What the agent says of the empty configuration file Muru gives it
    # is not among its last lines (issue 1335).

    assert "was empty" not in report, report

    # An argument that sets a flag which is Muru's is refused when the
    # settings are read, and no agent is started (issue 1333).

    settings = directory / "muru.toml"
    sound = settings.read_text()
    settings.write_text(sound + 'args = ["--protocol", "http2", "--url=http://127.0.0.1:8000"]\n')

    with pytest.raises(RuntimeError) as failure:
        start(directory, state)

    report = str(failure.value)
    assert "tunnel: args:" in report, report
    assert "sets --url, which is Muru's to set" in report, report
    assert "serving plain_wsgi" not in report, report
    settings.write_text(sound)

    # A missing agent is told before anything is started.

    (directory / "agent").unlink()

    with pytest.raises(RuntimeError) as failure:
        start(directory, state)

    assert "./agent" in str(failure.value), failure.value
    assert (state / "starts").read_text().count("\n") == 1


@pytest.mark.slow
def test_a_run_fails_when_its_tunnel_is_not_ready_in_time(tmp_path: Path) -> None:
    # The agent runs but never connects: the run gives it 30 seconds.

    directory, state = project(tmp_path)
    began = time.monotonic()

    with pytest.raises(RuntimeError) as failure:
        start(directory, state, mode="never-ready")

    report = str(failure.value)
    assert 25 < time.monotonic() - began < 60, report
    assert "INF starting tunnel fake-1.trycloudflare.com" in report, report
    assert "serving plain_wsgi" not in report, report


def stand_in(directory: Path) -> Path:
    """A command that runs the stand-in agent, by its absolute path."""

    agent = directory / "agent"
    agent.write_text(f'#!/bin/sh\nexec "{sys.executable}" "{FAKE}" "$@"\n')
    agent.chmod(0o755)
    return agent


def pid_alive(pid: int) -> bool:
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False

    return True


def test_a_daemon_s_tunnel_listener_is_served_through_an_agent_it_keeps(tmp_path: Path) -> None:
    state = tmp_path / "agent-state"
    run_dir = support.short_dir("muru-run-")
    socket = run_dir / "t" / "cloudflared.sock"
    listener = (
        "\n[[listener]]\n"
        f"tunnel = {{ token = {{ store = 'node', key = 'tunnel-token' }}, "
        f"command = '{stand_in(tmp_path)}', args = ['--protocol', 'http2'] }}\n"
    )
    daemon = start_daemon(
        tmp_path,
        run_dir=run_dir,
        listeners=[(support.free_port(), False)],
        config_extra=listener
        + "\n[secrets.store.node]\nkind = 'file'\n\n[daemon]\npass_env = ['FAKE_CLOUDFLARED_*']\n",
        env={
            "FAKE_CLOUDFLARED_STATE": str(state),
            "FAKE_CLOUDFLARED_ORIGIN": str(socket),
            "FAKE_CLOUDFLARED_LAST_REQUEST": "0.5",
            # What a shell may hold for a cloudflared of its own.
            "TUNNEL_TOKEN": "inherited",
        },
    )
    config = tmp_path / "muru.toml"

    def tunnel() -> dict[str, object]:
        status = json.loads(daemon.muructl("status", "--json").stdout)
        return status["tunnels"][0] if status.get("tunnels") else {}

    try:
        # The listener's socket is there whether or not the agent is, and
        # a tunnel whose token the store does not have never stops the
        # daemon: it is said, and the agent is tried again.

        assert wait_for(lambda: tunnel().get("state") == "failed"), tunnel()
        assert tunnel()["socket"] == f"unix:{socket}"
        assert "secret node/tunnel-token: not found" in str(tunnel()["detail"])
        assert "tunnel.failed" in daemon.events()
        assert socket.is_socket() and socket.stat().st_mode & 0o777 == 0o600
        shown = daemon.muructl("status").stdout
        assert f"tunnel   cloudflared failed (cloudflared) on unix:{socket}: " in shown, shown

        daemon.muructl("secret", "set", "node", "tunnel-token", stdin="the-token\n")
        daemon.deploy("shop", SHOP)
        assert wait_for(lambda: tunnel().get("state") == "up"), tunnel()

        # The agent is run for a named tunnel: no origin on its command
        # line, the settings' arguments before the command, and the token
        # of the store in its environment, not the one the daemon's own
        # environment held.

        arguments = json.loads((state / "args.json").read_text())
        assert arguments[:2] == ["tunnel", "--no-autoupdate"], arguments
        assert arguments[-3:] == ["--protocol", "http2", "run"], arguments
        assert "--url" not in arguments and "--token" not in arguments, arguments
        assert "the-token" not in " ".join(arguments)
        assert json.loads((state / "env.json").read_text()) == ["TUNNEL_TOKEN"]
        digest = hashlib.sha256(b"the-token").hexdigest()
        assert (state / "token.sha256").read_text() == digest

        # A visitor's request arrives on the socket and is served, with
        # the visitor's address taken from the tunnel.

        status, _, _ = through(state, "GET", "/info")
        assert status == 200
        agent = int((state / "pid").read_text())
        assert tunnel()["pid"] == agent
        access = json.loads((tmp_path / "logs" / "access.log").read_text().splitlines()[-1])
        assert (access["client"], access["listener"]) == ("203.0.113.7", "cloudflared"), access
        assert access["host"] == "tunnel.example.com", access
        shown = daemon.muructl("status").stdout
        assert f"tunnel   cloudflared up (cloudflared, pid {agent}) on unix:{socket}\n" in shown, (
            shown
        )

        # The requests through the tunnel are counted by application and
        # by the tunnel's listener, and the gate's family stays a run's.

        metrics = daemon.muructl("metrics").stdout
        counted = 'muru_tunnel_requests_total{app="shop",listener="cloudflared",status="2xx"} 1'
        assert wait_for(lambda: counted in daemon.muructl("metrics").stdout), metrics
        assert "muru_tunnel_gate_total" not in metrics

        # The token is changed in its store, and a restart by hand has
        # a new agent take it (issue 1340). One that does not connect in
        # the time it is given is stopped, and the agent that runs stays
        # the tunnel's.

        daemon.muructl("secret", "set", "node", "tunnel-token", stdin="another-token\n")
        kept = {name: (state / name).read_text() for name in ("pid", "port")}
        (state / "mode").write_text("never-ready")
        refused = daemon.muructl("tunnel", "restart", "cloudflared", "--timeout", "2s", check=False)
        assert refused.returncode != 0, refused.stdout
        assert "the new agent did not say it was connected within 2s" in refused.stderr
        assert "the agent that runs was left as it is" in refused.stderr, refused.stderr
        assert "tunnel.restart_failed" in daemon.events()
        unconnected = int((state / "pid").read_text())
        assert unconnected != agent and wait_for(lambda: not pid_alive(unconnected))
        assert tunnel()["pid"] == agent and tunnel()["state"] == "up", tunnel()

        (state / "mode").unlink()
        (state / "last").unlink(missing_ok=True)

        for name, text in kept.items():
            (state / name).write_text(text)

        # A restart starts a new agent beside the one that runs and
        # stops the old one once the new one is connected: requests are
        # answered throughout, the one the old agent makes as it stops
        # included, and the new agent has the store's token.

        statuses: list[int] = []
        restarted = threading.Event()

        def visit() -> None:
            while not restarted.is_set():
                statuses.append(through(state, "GET", "/")[0])

        visitor = threading.Thread(target=visit)
        visitor.start()

        try:
            answer = json.loads(daemon.muructl("tunnel", "restart", "--json").stdout)
        finally:
            restarted.set()
            visitor.join()

        assert statuses and set(statuses) == {200}, statuses
        assert (answer["name"], answer["previous_pid"]) == ("cloudflared", agent), answer
        assert not pid_alive(agent)
        assert (state / "last").read_text() == "200"
        (state / "last").unlink()
        previous, agent = agent, int((state / "pid").read_text())
        assert agent != previous and answer["pid"] == agent == tunnel()["pid"], answer
        assert answer["tunnel"]["state"] == tunnel()["state"] == "up", answer
        digest = hashlib.sha256(b"another-token").hexdigest()
        assert (state / "token.sha256").read_text() == digest
        assert "tunnel.restarted" in daemon.events()
        assert through(state, "GET", "/info")[0] == 200

        # Nothing of either token is written down.

        record = daemon.files_dir / "t" / "cloudflared" / "tunnel.toml"
        assert record.exists()

        for written in [*daemon.files_dir.rglob("*"), *(tmp_path / "logs").rglob("*")]:
            if written.is_file():
                content = written.read_bytes()
                assert b"the-token" not in content and b"another-token" not in content, written

        # A restart of the daemon takes the agent over as it runs, which
        # is the one the restart by hand started.

        daemon.muructl("daemon", "restart")
        assert wait_for(lambda: "tunnel.adopted" in daemon.events())
        assert tunnel()["pid"] == agent and tunnel()["state"] == "up", tunnel()
        assert len((state / "starts").read_text().splitlines()) == 3
        assert through(state, "GET", "/info")[0] == 200

        # A reload that removes the listener stops the agent while the
        # edge still has the listener: the request the agent makes as it
        # stops is answered. The socket and the agent's files go.

        with_tunnel = config.read_text()
        config.write_text(with_tunnel.replace(listener, ""))
        reloaded = daemon.muructl("daemon", "reload").stdout
        assert "the tunnels' agents (that of cloudflared stopped)" in reloaded, reloaded
        assert wait_for(lambda: not pid_alive(agent))
        assert (state / "last").read_text() == "200"
        assert wait_for(lambda: not socket.exists())
        assert not record.exists() and not (run_dir / "t" / "cloudflared").exists()
        assert json.loads(daemon.muructl("status", "--json").stdout)["tunnels"] == []

        # One that adds it again starts an agent once the edge has the
        # listener.

        (state / "last").unlink()
        config.write_text(with_tunnel)
        daemon.muructl("daemon", "reload")
        assert wait_for(lambda: tunnel().get("state") == "up"), tunnel()
        assert through(state, "GET", "/info")[0] == 200
        agent = int((state / "pid").read_text())

        # A shutdown stops the agent first, and the edge accepts until it
        # has gone.

        daemon.stop()
        assert not pid_alive(agent)
        assert (state / "last").read_text() == "200"
        assert not socket.exists()
    finally:
        daemon.stop()


def test_a_serve_s_required_tunnel_holds_readiness_and_stops_first(tmp_path: Path) -> None:
    state = tmp_path / "agent-state"
    run_dir = support.short_dir("muru-serve-")
    socket = run_dir / "t" / "cloudflared.sock"
    admin_port = support.free_port()
    (tmp_path / "token").write_text("the-token\n")
    config = tmp_path / "serve.toml"
    config.write_text(
        f"[serve.tunnel]\ntoken = {{ file = 'token' }}\ncommand = '{stand_in(tmp_path)}'\n"
    )
    serve = start_serve(
        tmp_path,
        "--config",
        str(config),
        "--run-dir",
        str(run_dir),
        "--admin-listen",
        f"127.0.0.1:{admin_port}",
        "--shutdown-budget",
        "6s",
        env={
            "FAKE_CLOUDFLARED_STATE": str(state),
            "FAKE_CLOUDFLARED_MODE": "ready-when-told",
            "FAKE_CLOUDFLARED_ORIGIN": str(socket),
            "FAKE_CLOUDFLARED_LAST_REQUEST": "0.5",
        },
    )
    serve.admin_port = admin_port

    try:
        # The agent is started once the application is ready, and
        # readiness waits for the tunnel while the listen address serves.

        serve.wait_for("the tunnel's agent was started", timeout=30)
        assert f"tunnel on unix:{socket}; its agent is started once" in serve.output()
        assert serve.admin("/readyz") == (503, "not ready: the required tunnel is not up\n")
        assert serve.get("/")[0] == 200
        assert socket.is_socket() and socket.stat().st_mode & 0o777 == 0o600

        assert wait_for(lambda: (state / "token.sha256").exists()), serve.output()
        arguments = json.loads((state / "args.json").read_text())
        assert arguments[-1] == "run" and "--url" not in arguments, arguments
        assert "the-token" not in " ".join(arguments)
        digest = hashlib.sha256(b"the-token").hexdigest()
        assert (state / "token.sha256").read_text() == digest

        # Once the agent says its tunnel is connected the container is
        # ready, and a visitor's request is served through it.

        (state / "ready").write_text("")
        assert wait_for(lambda: serve.admin("/readyz")[0] == 200), serve.output()
        assert through(state, "GET", "/")[0] == 200
        muructl_path = support.muructl_path()
        assert muructl_path is not None
        status = json.loads(
            subprocess.run(
                [str(muructl_path), "status", "--json", "--socket", str(run_dir / "admin.sock")],
                capture_output=True,
                text=True,
                check=True,
                timeout=60,
            ).stdout
        )
        counted = re.compile(
            r'muru_tunnel_requests_total\{app="[^"]+",listener="cloudflared",status="2xx"\} 1\n'
        )
        assert wait_for(lambda: counted.search(serve.admin("/metrics")[1])), serve.admin("/metrics")
        (tunnel,) = status["tunnels"]
        agent = int((state / "pid").read_text())
        shown = subprocess.run(
            [str(muructl_path), "status", "--socket", str(run_dir / "admin.sock")],
            capture_output=True,
            text=True,
            check=True,
            timeout=60,
        ).stdout
        assert f"tunnel   cloudflared up (cloudflared, pid {agent}) on unix:{socket}\n" in shown, (
            shown
        )
        assert (tunnel["name"], tunnel["state"], tunnel["pid"]) == ("cloudflared", "up", agent), (
            tunnel
        )
        assert tunnel["socket"] == f"unix:{socket}"

        # The application is told the public host and its scheme's port
        # as the server's, the socket having neither (issue 1342).

        environ = json.loads(through(state, "GET", "/info")[2])["environ"]
        assert environ["HTTP_HOST"] == "tunnel.example.com", environ
        assert (environ["SERVER_NAME"], environ["SERVER_PORT"]) == ("tunnel.example.com", "443")

        # At a stop the agent goes first: the edge answers the request
        # the agent makes as it stops, and the socket goes with the serve.

        assert serve.stop() == 0
        assert not pid_alive(agent)
        assert (state / "last").read_text() == "200"
        assert "the tunnel's agent stopped in " in serve.output(), serve.output()
        assert not socket.exists()
    finally:
        serve.stop()
