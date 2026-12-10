"""Secrets (design specification section 10.8): a release's environment
refers to secrets by store and key, the daemon resolves them when the
release starts from a file, env or exec store, delivers them as variables
or as files, and never records, exports or prints their values."""

from __future__ import annotations

import json
import os
import stat
import subprocess
import sys
import textwrap
import time
from collections.abc import Callable
from pathlib import Path

from support import server as support
from support.daemon import Daemon, start_daemon

PLAIN = support.FIXTURES


def env_of(daemon: Daemon, name: str) -> dict[str, object]:
    response = daemon.get(f"/env?name={name}")
    assert response.status == 200, response.body
    return dict(json.loads(response.body))


def test_a_store_added_by_reload_serves_the_next_release(tmp_path: Path) -> None:
    daemon = start_daemon(
        tmp_path,
        listeners=[(support.free_port(), False)],
        env={"CI_TOKEN": "token-from-the-daemon-environment"},
    )

    try:
        refused = daemon.muructl(
            "deploy",
            "plain",
            str(PLAIN),
            "--python",
            sys.executable,
            "--entrypoint",
            "plain_wsgi:application",
            "--processes",
            "1",
            "--secret",
            "CI_TOKEN=ci:CI_TOKEN",
            check=False,
        )
        assert refused.returncode != 0
        assert "no secret store named ci" in refused.stdout + refused.stderr

        with (daemon.base / "muru.toml").open("a") as handle:
            handle.write("\n[secrets.store.ci]\nkind = 'env'\n")

        reloaded = daemon.muructl("daemon", "reload").stdout
        assert "changed [secrets.store.NAME] (the stores are ci)" in reloaded, reloaded
        assert "is ready and serving" in daemon.deploy(
            "plain",
            PLAIN,
            "--entrypoint",
            "plain_wsgi:application",
            "--processes",
            "1",
            "--secret",
            "CI_TOKEN=ci:CI_TOKEN",
        )
        assert env_of(daemon, "CI_TOKEN")["value"] == "token-from-the-daemon-environment"
    finally:
        daemon.stop()


def test_secrets_are_resolved_from_every_kind_of_store_and_never_shown(tmp_path: Path) -> None:
    secrets_dir = tmp_path / "state" / "secrets"
    daemon = start_daemon(
        tmp_path,
        config_extra=(
            "[secrets.store.local]\nkind = 'file'\n\n"
            "[secrets.store.mounted]\nkind = 'file'\n\n"
            "[secrets.store.ci]\nkind = 'env'\n\n"
            "[secrets.store.vault]\nkind = 'exec'\n"
            "command = ['sh', '-c', 'printf value-for-%s ${store:key}']\n"
            "timeout = '5s'\n"
        ),
        env={"CI_TOKEN": "token-from-the-daemon-environment"},
    )

    try:
        # The file store is managed by key, through the daemon when it
        # runs (issue 1228), and the value comes from standard input so
        # it never sits in a command line or a shell history.

        completed = daemon.muructl("secret", "set", "local", "db-password", stdin="hunter2\n")
        assert completed.stdout.strip() == "muru: secret local/db-password set"
        listed = daemon.muructl("secret", "list", "local").stdout.split()
        assert listed[:2] == ["db-password:", "set"] and listed[2].endswith("Z"), listed
        answer = json.loads(daemon.muructl("secret", "list", "local", "--json").stdout)
        (entry,) = answer["secrets"]
        assert entry["key"] == "db-password" and entry["has_value"], entry
        assert "writable" not in entry, entry
        assert entry["set_unix_ms"] > 0 and "hunter2" not in json.dumps(answer), answer

        # Issue 1253: the daemon writes any file store, with no key to
        # mark it, but not one whose directory its user cannot write,
        # which it names with the store; and it takes a value that is
        # text, not empty and not too long. What is refused leaves the
        # old value. The superuser writes a directory whatever its mode.

        mounted = secrets_dir / "mounted"
        daemon.muructl("secret", "set", "mounted", "token", stdin="mounted-value\n")
        mounted.chmod(0o500)
        unwritable = (
            f"the directory of the secret store mounted, {mounted}, cannot be written by "
            "{who} (Permission denied (os error 13))"
        )

        for store, why in (
            ("mounted", unwritable.format(who="the daemon's user")),
            ("ci", "secret store ci is not a file store"),
            ("nowhere", "no secret store named nowhere"),
        ):
            if store == "mounted" and os.geteuid() == 0:
                continue

            refused = daemon.muructl("secret", "set", store, "token", check=False, stdin="x\n")
            assert refused.returncode != 0 and why in refused.stderr, refused
            refused = daemon.muructl("secret", "remove", store, "token", check=False)
            assert refused.returncode != 0 and why in refused.stderr, refused

        assert (mounted / "token").read_text() == "mounted-value"

        for value, why in (("\n", "the value is empty"), ("x" * 65537, "at most 65536")):
            refused = daemon.muructl(
                "secret", "set", "local", "db-password", check=False, stdin=value
            )
            assert refused.returncode != 0 and why in refused.stderr, refused.stderr[:300]

        # Each change is an event that names the store and the key.

        events = daemon.muructl("events").stdout
        assert "secret.set" in events and "the secret local/db-password was set" in events, events
        written = secrets_dir / "local" / "db-password"
        assert written.read_text() == "hunter2"
        assert stat.S_IMODE(written.stat().st_mode) == 0o600
        assert stat.S_IMODE(written.parent.stat().st_mode) == 0o700

        # Setting the key again replaces the value in one step, leaving
        # no other file in the store. A key that is not one file of the
        # store is refused by set and by remove alike, so a removal
        # reaches nothing outside the store.

        daemon.muructl("secret", "set", "local", "db-password", stdin="hunter2\n")
        assert [path.name for path in written.parent.iterdir()] == ["db-password"]
        outside = secrets_dir / "outside"
        outside.write_text("kept")

        for command in (["set"], ["remove"]):
            refused = daemon.muructl(
                "secret", *command, "local", "../outside", check=False, stdin="x\n"
            )
            assert refused.returncode != 0
            assert "is not a valid key" in refused.stderr, refused.stderr

        assert outside.read_text() == "kept"
        missing = daemon.muructl("secret", "remove", "local", "nothing", check=False)
        assert "the key nothing has no value" in missing.stderr, missing.stderr

        assert daemon.deploy(
            "plain",
            PLAIN,
            "--entrypoint",
            "plain_wsgi:application",
            "--processes",
            "1",
            "--env",
            "SETTINGS=production",
            "--secret",
            "DB_PASSWORD=local:db-password",
            "--secret",
            "CI_TOKEN=ci:CI_TOKEN",
            "--secret",
            "API_KEY=vault:shop/api-key:file",
        ) == ("muru: release plain@r1 is ready and serving")

        assert env_of(daemon, "SETTINGS")["value"] == "production"
        assert env_of(daemon, "DB_PASSWORD")["value"] == "hunter2"
        assert env_of(daemon, "CI_TOKEN")["value"] == "token-from-the-daemon-environment"
        api_key = env_of(daemon, "API_KEY")
        assert api_key["value"] is None, "a file secret is not in the environment"
        assert api_key["content"] == "value-for-shop/api-key"
        file_path = Path(str(api_key["file"]))
        assert file_path.name == "API_KEY"
        assert stat.S_IMODE(file_path.stat().st_mode) == 0o400

        # A command reads a file of its own, which goes when it ends, and
        # leaves the host's in place.

        read = "import os; path = os.environ['API_KEY_FILE']; print(path, open(path).read())"
        ran = daemon.muructl("exec", "plain", "--", "python", "-c", read).stdout
        command_file, content = ran.split()[-2:]
        assert content == "value-for-shop/api-key"
        assert Path(command_file) != file_path
        assert not Path(command_file).exists()
        commands = daemon.files_dir / "c"
        assert not commands.exists() or list(commands.iterdir()) == []
        assert file_path.exists()

        # What the daemon records, exports and prints names the store and
        # key, never the value.

        exported = daemon.muructl("deployment", "export").stdout
        assert "store = 'local'" in exported or 'store = "local"' in exported
        assert "key = 'db-password'" in exported or 'key = "db-password"' in exported
        assert "as = 'file'" in exported or 'as = "file"' in exported
        assert "SETTINGS = 'production'" in exported or 'SETTINGS = "production"' in exported
        assert "hunter2" not in exported
        assert "hunter2" not in daemon.muructl("events").stdout
        assert "hunter2" not in daemon.muructl("release", "list").stdout
        assert "hunter2" not in daemon.log()
        state = (tmp_path / "state").rglob("*")

        for path in state:
            if (
                path.is_file()
                and path.suffix in {"", ".db", ".sqlite"}
                and "secrets" not in path.parts
            ):
                assert b"hunter2" not in path.read_bytes(), path

        # Removing the key, then a release that needs it fails to start
        # with a message that names the key.

        assert "removed" in daemon.muructl("secret", "remove", "local", "db-password").stdout
        assert daemon.muructl("secret", "list", "local").stdout.strip() == "no secrets in local"
        events = daemon.muructl("events").stdout
        assert "the secret local/db-password was removed" in events, events
        assert "hunter2" not in events
        failed = daemon.muructl(
            "deploy",
            "plain",
            str(PLAIN),
            "--entrypoint",
            "plain_wsgi:application",
            "--processes",
            "1",
            "--secret",
            "DB_PASSWORD=local:db-password",
            "--python",
            sys.executable,
            check=False,
        )
        assert failed.returncode != 0
        text = failed.stdout + failed.stderr
        assert "secret local/db-password: not found" in text
        assert daemon.releases("plain")[0] == {
            "release": "plain@r2",
            "state": "failed",
            "serving": "",
        }
        assert daemon.get("/").status == 200, "the first release keeps serving"

        # Once the release stops, its host's secret file goes too.

        daemon.muructl("drain", "plain@r1")
        assert not file_path.exists()

        # A store's table has no writable key, and a file that still
        # has it is refused as any unknown key is.

        config = daemon.base / "muru.toml"
        before = config.read_text()
        config.write_text(before.replace("kind = 'env'\n", "kind = 'env'\nwritable = true\n"))
        refused = daemon.muructl("daemon", "reload", check=False)
        assert refused.returncode != 0
        assert "unknown field `writable`" in refused.stdout + refused.stderr, refused
        config.write_text(before)

        # With no daemon running the store's files are written as they
        # are with one, by the same checks, and the directory that
        # cannot be written is refused the same way, for this user.

        daemon.stop()

        if os.geteuid() != 0:
            why = unwritable.format(who="the user running this command")
            refused = daemon.muructl("secret", "set", "mounted", "token", check=False, stdin="x\n")
            assert refused.returncode != 0 and why in refused.stderr, refused
            refused = daemon.muructl("secret", "remove", "mounted", "token", check=False)
            assert refused.returncode != 0 and why in refused.stderr, refused

        mounted.chmod(0o700)
        daemon.muructl("secret", "set", "local", "offline", stdin="kept-offline\n")
        assert (secrets_dir / "local" / "offline").read_text() == "kept-offline"
        listed = daemon.muructl("secret", "list", "local").stdout
        assert listed.startswith("offline: set "), listed
        refused = daemon.muructl("secret", "set", "local", "../outside", check=False, stdin="x")
        assert "is not a valid key" in refused.stderr, refused
        refused = daemon.muructl("secret", "set", "--app", "plain", "token", check=False, stdin="x")
        assert "no daemon is running" in refused.stderr, refused
        daemon.muructl("secret", "remove", "local", "offline")
        assert not (secrets_dir / "local" / "offline").exists()
    finally:
        daemon.stop()


def test_declared_releases_carry_env_tables_and_unknown_stores_are_refused(
    tmp_path: Path,
) -> None:
    daemon = start_daemon(tmp_path, config_extra="[secrets.store.local]\nkind = 'file'\n")

    try:
        daemon.muructl("secret", "set", "local", "greeting", stdin="hello\n")
        config = tmp_path / "plain.toml"
        config.write_text(
            "[app.plain.release.r1]\n"
            f"source = '{PLAIN}'\n"
            "entrypoint = 'plain_wsgi:application'\n"
            f"python = '{sys.executable}'\n"
            "processes = 1\n\n"
            "[app.plain.release.r1.env]\n"
            "MODE = 'declared'\n"
            "GREETING = { secret = { store = 'local', key = 'greeting' } }\n"
            "NOTE = { secret = { store = 'local', key = 'greeting' }, as = 'file' }\n"
        )
        applied = daemon.muructl("apply", "-f", str(config), check=False)
        assert applied.returncode == 0, applied.stdout + applied.stderr
        assert env_of(daemon, "MODE")["value"] == "declared"
        assert env_of(daemon, "GREETING")["value"] == "hello"
        assert env_of(daemon, "NOTE")["content"] == "hello"
        assert daemon.muructl("deployment", "diff", "-f", str(config), check=False).returncode == 0

        config.write_text(
            "[app.plain.release.r2]\n"
            f"source = '{PLAIN}'\n"
            "entrypoint = 'plain_wsgi:application'\n"
            f"python = '{sys.executable}'\n"
            "processes = 1\n\n"
            "[app.plain.release.r2.env]\n"
            "TOKEN = { secret = { store = 'nowhere', key = 'x' } }\n"
        )
        refused = daemon.muructl("apply", "-f", str(config), check=False)
        assert refused.returncode != 0
        assert "no secret store named nowhere" in refused.stdout + refused.stderr
    finally:
        daemon.stop()


PLAIN_PROJECT = textwrap.dedent(
    """
    [project]
    name = "plain"
    version = "0"

    [tool.muru]
    entrypoint = "plain_wsgi:application"
    processes = 1

    [tool.muru.env]
    A_NOTE = { secret = "greeting", as = "file" }
    """
)

SERVICE_PROJECT = textwrap.dedent(
    """
    [project]
    name = "shop"
    version = "0"

    [tool.muru]
    entrypoint = "plain_wsgi:application"
    processes = 1

    [tool.muru.env]
    SHOP_NOTE = { secret = "greeting", as = "file" }

    [tool.muru.services.worker]
    command = ["python", "-c", "import time; time.sleep(600)"]

    [tool.muru.services.worker.env]
    WORKER_NOTE = { secret = "greeting", as = "file" }
    """
)

# A template that has no value when the process is started: nothing sets
# the variable it refers to.

NO_VALUE = '{ template = "${env:MURU_TEST_NEVER_SET}" }'


def wait_until(condition: Callable[[], bool], timeout: float = 20.0) -> None:
    deadline = time.monotonic() + timeout

    while not condition() and time.monotonic() < deadline:
        time.sleep(0.1)

    assert condition()


def test_a_start_that_is_given_up_leaves_no_secret_files(tmp_path: Path) -> None:
    """Issue 1040: a release or a service whose start is given up after its
    secrets delivered as files were written has none left on disk."""

    # The secrets the projects name are kept in the store by their names.

    daemon = start_daemon(
        tmp_path,
        config_extra="[secrets.store.local]\nkind = 'file'\n\n"
        "[secrets.default]\nstore = 'local'\nkey = '${secret:name}'\n",
    )
    files = daemon.files_dir
    applied_file = tmp_path / "applied.toml"

    def apply(text: str) -> tuple[int, str]:
        applied_file.write_text(text)
        done = daemon.muructl("apply", "-f", str(applied_file), check=False)
        return done.returncode, done.stdout + done.stderr

    def delivered(name: str) -> list[Path]:
        return sorted(files.rglob(name))

    def failed(kind: str, subject: str) -> list[str]:
        lines = daemon.muructl("events").stdout.splitlines()
        return [line for line in lines if f" {kind} " in line and f" {subject} " in line]

    def deploy_failing(env: str) -> str:
        (plain / "pyproject.toml").write_text(PLAIN_PROJECT + env)
        done = daemon.muructl(
            "deploy", "plain", str(plain), "--python", sys.executable, check=False
        )
        assert done.returncode != 0, done
        return done.stdout + done.stderr

    try:
        daemon.muructl("secret", "set", "local", "greeting", stdin="hello\n")
        plain = tmp_path / "plain"
        plain.mkdir()
        (plain / "plain_wsgi.py").write_text((PLAIN / "plain_wsgi.py").read_text())

        # A release whose second secret cannot be read from its store:
        # the first was written by then, and the start ends there. The
        # key has a value, so the deploy is not refused for lacking one
        # (issue 1228), but the value is not text.

        (tmp_path / "state" / "secrets" / "local" / "unread").write_bytes(b"\xff\xfe")
        said = deploy_failing("B_TOKEN = { secret = 'unread' }\n")
        assert "secret local/unread: " in said, said
        assert daemon.releases("plain")[0]["state"] == "failed"
        assert delivered("A_NOTE") == []

        # A release whose template has no value: that is found once its
        # environment is built, in a later stage of the start.

        said = deploy_failing(f"BROKEN = {NO_VALUE}\n")
        assert "MURU_TEST_NEVER_SET" in said, said
        assert daemon.releases("plain")[0]["state"] == "failed"
        assert delivered("A_NOTE") == []
        hosts = files / "h"
        assert not hosts.exists() or list(hosts.rglob("secrets")) == []

        # A service of the node's own that cannot be started.

        code, said = apply(
            "[service.keeper]\n"
            "command = ['/bin/sh', '-c', 'sleep 600']\n\n"
            "[service.keeper.env]\n"
            "KEEPER_NOTE = { secret = { store = 'local', key = 'greeting' }, as = 'file' }\n"
            f"BROKEN = {NO_VALUE}\n"
        )
        assert code == 0, said
        wait_until(lambda: failed("service.failed", "keeper") != [])
        assert "MURU_TEST_NEVER_SET" in failed("service.failed", "keeper")[0]
        assert delivered("KEEPER_NOTE") == []

        # A project's service that cannot be started, which is tried
        # again at each check: neither its own secret nor the release's,
        # delivered for the service, is left between the attempts, while
        # the release's host keeps its own.

        project = tmp_path / "shop"
        project.mkdir()
        (project / "plain_wsgi.py").write_text((PLAIN / "plain_wsgi.py").read_text())
        (project / "pyproject.toml").write_text(SERVICE_PROJECT + f"BROKEN = {NO_VALUE}\n")
        assert daemon.deploy("shop", project) == "muru: release shop@r1 is ready and serving"
        wait_until(lambda: failed("service.failed", "shop/worker") != [])
        assert "MURU_TEST_NEVER_SET" in failed("service.failed", "shop/worker")[0]
        host_note = daemon.host_files("shop@r1") / "secrets" / "SHOP_NOTE"
        assert host_note.exists()
        wait_until(lambda: delivered("WORKER_NOTE") == [])
        wait_until(lambda: delivered("SHOP_NOTE") == [host_note])

        # The same service once it can be started has both, beside those
        # of the hosts of the two releases.

        (project / "pyproject.toml").write_text(SERVICE_PROJECT)
        assert daemon.deploy("shop", project, "--wait-services") == (
            "muru: release shop@r2 is ready and serving"
        )
        (worker_note,) = delivered("WORKER_NOTE")
        assert worker_note.read_text() == "hello"
        assert delivered("SHOP_NOTE") == sorted(
            [
                host_note,
                daemon.host_files("shop@r2") / "secrets" / "SHOP_NOTE",
                worker_note.parent / "SHOP_NOTE",
            ]
        )
    finally:
        daemon.stop()

    # What ran has stopped with the daemon, and nothing is left.

    assert sorted(files.rglob("*NOTE")) == []


def test_the_secret_commands_need_a_file_store() -> None:
    muructl = support.muructl_path()
    assert muructl is not None
    completed = subprocess.run(
        [str(muructl), "secret", "list", "missing", "--config", "/nonexistent/muru.toml"],
        capture_output=True,
        text=True,
        check=False,
        timeout=30,
    )
    assert completed.returncode != 0
    assert "no secret store named missing" in completed.stderr
