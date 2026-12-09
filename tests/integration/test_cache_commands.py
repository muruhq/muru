"""The muructl cache commands on the user cache and the daemon's
re-creatable data (design specification section 13.8), through a running
daemon and with none running."""

from __future__ import annotations

import json
import sqlite3
import subprocess
import time
from pathlib import Path
from typing import Any

from support import provisioning as prov
from support import server as support
from support.daemon import SHOP, Daemon, start_daemon


def muructl(*arguments: str, check: bool = True) -> subprocess.CompletedProcess[str]:
    """Run muructl with no daemon of its own to find."""

    binary = support.muructl_path()
    assert binary is not None
    completed = subprocess.run(
        [str(binary), *arguments],
        capture_output=True,
        text=True,
        check=False,
        timeout=60,
    )

    if check and completed.returncode != 0:
        raise AssertionError(f"{' '.join(arguments)} failed: {completed.stdout}{completed.stderr}")

    return completed


def write(path: Path, content: bytes = b"x" * 8192) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(content)


def by_name(report: dict[str, Any]) -> dict[str, dict[str, Any]]:
    return {item["name"]: item for item in report["entries"]}


def seed_user_cache(cache: Path) -> None:
    write(cache / "runtime/1.0.0/cp313/muru/__init__.py")
    write(cache / "runtime/1.1.0/cp314t/muru/__init__.py")
    write(cache / "certs/dev.pem")


def seed_state(state: Path) -> None:
    write(state / "runtime/1.0.0/cp313/muru/__init__.py")
    write(state / "uv-cache/alice/wheel")
    write(state / "python/cpython-3.13/bin/python3.13")


def test_cache_list_through_a_daemon_and_without_one(tmp_path: Path) -> None:
    cache = tmp_path / "cache"
    seed_user_cache(cache)
    state = tmp_path / "state"
    run = support.short_dir("muru-run-")
    where = ["--cache-dir", str(cache), "--run-dir", str(run), "--state-dir", str(state)]

    # With no daemon both areas come from the files.

    seed_state(state)
    report = json.loads(muructl("cache", "list", *where, "--json").stdout)
    user = by_name(report["user"])
    assert user["1.0.0/cp313"]["kind"] == "runtime" and user["1.0.0/cp313"]["size"] > 0
    assert user["1.1.0/cp314t"]["tag"] == "cp314t"
    assert "certs" not in user, "certificates are not cache: an old directory is not listed"
    assert report["user"]["total"] > 0
    daemon_area = by_name(report["daemon"])
    assert daemon_area["uv-cache/alice"]["kind"] == "uv_cache"
    assert daemon_area["python/cpython-3.13"]["kind"] == "python"

    text = muructl("cache", "list", *where).stdout
    assert "USER CACHE" in text and "DAEMON DATA" in text and "1.0.0/cp313" in text

    only = json.loads(muructl("cache", "list", "user", *where, "--json").stdout)
    assert "daemon" not in only and "user" in only

    # Through a daemon the daemon's area comes from it.

    daemon = start_daemon(tmp_path, run_dir=run, listeners=[(support.free_port(), False)])

    try:
        daemon.deploy("shop", SHOP, "--processes", "1")
        report = json.loads(muructl("cache", "list", *where, "--json").stdout)
        assert by_name(report["daemon"])["python/cpython-3.13"]["size"] > 0

        # A --state-dir that is not the daemon's is refused.

        refused = muructl(
            "cache",
            "list",
            "daemon",
            "--run-dir",
            str(run),
            "--state-dir",
            str(tmp_path),
            check=False,
        )
        assert refused.returncode != 0 and "keeps its state in" in refused.stderr

        # Prune through the daemon: its area is worked on by the daemon,
        # which keeps the version it runs. The runtime library named by
        # version and the unused Python go.

        version = muructl("--version").stdout.split()[-1].replace("-alpha.", "a")
        write(state / f"runtime/{version}/cp313/muru/__init__.py")
        plan = json.loads(muructl("cache", "prune", "daemon", *where, "--dry-run", "--json").stdout)
        assert plan["daemon"]["dry_run"] is True
        assert {item["name"] for item in plan["daemon"]["removed"]} == {
            "1.0.0/cp313",
            "python/cpython-3.13",
        }, "the daemon's own runtime library stays"
        assert (state / "python/cpython-3.13").exists(), "a dry run changes nothing"

        refused = muructl("cache", "prune", "daemon", *where, check=False)
        assert refused.returncode != 0 and "--yes" in refused.stderr

        answer = json.loads(muructl("cache", "prune", "daemon", *where, "--yes", "--json").stdout)
        assert answer["daemon"]["freed"] > 0
        assert not (state / "python/cpython-3.13").exists()
        assert (state / f"runtime/{version}/cp313").exists()
        assert (state / "uv-cache/alice").exists(), "prune leaves uv's cache"
    finally:
        daemon.stop()

    # With no daemon the user cache and the daemon's files are worked on
    # directly. A named version goes; a clear takes the rest, with the
    # certificates directory an earlier Muru left there.

    answer = json.loads(
        muructl("cache", "prune", "user", *where, "--version", "1.0.0", "--yes", "--json").stdout
    )
    assert [item["name"] for item in answer["user"]["removed"]] == ["1.0.0/cp313"]
    assert not (cache / "runtime/1.0.0").exists()
    assert (cache / "runtime/1.1.0/cp314t").exists()

    refused = muructl("cache", "clear", "user", *where, check=False)
    assert refused.returncode != 0 and "--yes" in refused.stderr

    answer = json.loads(muructl("cache", "clear", "user", *where, "--yes", "--json").stdout)
    assert [item["name"] for item in answer["user"]["removed"]] == ["1.1.0/cp314t", "certs"]
    assert not (cache / "certs").exists()

    answer = json.loads(muructl("cache", "clear", "daemon", *where, "--yes", "--json").stdout)
    names = {item["name"] for item in answer["daemon"]["removed"]}
    assert names == {"uv-cache/alice", f"{version}/cp313"}, answer
    assert not (state / "uv-cache/alice").exists()


def test_the_daemon_prunes_its_cache_after_an_upgrade_and_a_removal(tmp_path: Path) -> None:
    # Issue 1202: with prune_cache set, the runtime libraries of other
    # versions go when the daemon starts as another version than the
    # one that last ran, and after releases are removed.

    state = tmp_path / "state"
    stale = state / "runtime/0.9.0/cp313"
    write(stale / "muru/__init__.py")
    daemon = start_daemon(tmp_path, config_extra="[daemon]\nprune_cache = true\n")

    try:
        # No daemon recorded its version on the state directory before.

        line = daemon.wait_for_log("after an upgrade (subject=cache)")
        assert "removed runtime libraries 0.9.0/cp313, giving back" in daemon.log(), line
        assert not stale.exists()

        effective = daemon.muructl("deployment", "show", "--effective").stdout
        assert "node: [daemon] prune_cache = true (daemon configuration)" in effective, effective

        # One prune after the removal, and none for a start that
        # removed nothing.

        for _ in range(3):
            daemon.deploy("shop", SHOP, "--processes", "1", "--retain", "0")

        write(stale / "muru/__init__.py")
        daemon.muructl("release", "remove", "shop@r1", "--yes")
        daemon.wait_for_log("after releases were removed (subject=cache)")
        assert not stale.exists()

        # A prune by hand through the daemon is recorded the same way.

        write(stale / "muru/__init__.py")
        daemon.muructl("cache", "prune", "daemon", "--yes")
        daemon.wait_for_log("by hand (subject=cache)")
        assert daemon.events().count("cache.pruned") == 3
    finally:
        daemon.stop()

    # The same version starts again and prunes nothing; told another
    # version ran last, it prunes and names it.

    write(stale / "muru/__init__.py")
    again = start_daemon(tmp_path, config_extra="[daemon]\nprune_cache = true\n")

    try:
        assert again.muructl("status").returncode == 0
    finally:
        again.stop()

    assert stale.exists()

    with sqlite3.connect(state / "muru.sqlite") as store:
        store.execute("UPDATE node_state SET value = '0.9.0' WHERE key = 'daemon_version'")

    upgraded = start_daemon(tmp_path, config_extra="[daemon]\nprune_cache = true\n")

    try:
        upgraded.wait_for_log("after an upgrade from version 0.9.0 (subject=cache)")
        assert not stale.exists()
    finally:
        upgraded.stop()


def uv_plan(daemon: Daemon, *flags: str) -> dict[str, Any]:
    """What a prune with --uv would do to the daemon's one uv cache, or did."""

    answer = json.loads(daemon.muructl("cache", "prune", "daemon", *flags, "--json").stdout)
    entries = [item for item in answer["daemon"]["removed"] if item["kind"] == "uv_cache"]
    assert [item["name"] for item in entries] == ["uv-cache/daemon"], answer
    return entries[0]


def test_the_daemon_keeps_its_uv_cache_within_bounds(tmp_path: Path) -> None:
    # Issue 1257: packages cleaned by what the locks of kept releases
    # name, a whole clean over max_size and past max_age, and a cache
    # for each build. Nothing here needs the network: the project has
    # no dependencies.

    wheels = prov.build_wheel(tmp_path, prov.muructl_version())
    base = tmp_path / "daemon"
    base.mkdir()
    state = base / "state"
    cache = state / "uv-cache/daemon"
    tools = f"\n[tools]\noffline = true\nwheel_dir = '{wheels}'\n"
    env = {"MURU_OFFLINE": "1", "UV_NO_GROUP": ""}
    daemon = start_daemon(
        base, config_extra=tools + "\n[daemon.uv_cache]\nmode = 'keep'\n", env=env
    )
    config = base / "muru.toml"
    listener = config.read_text().split("[tools]")[0]

    def bump(source: Path, version: str) -> None:
        text = (source / "pyproject.toml").read_text()
        (source / "pyproject.toml").write_text(text.replace("0.0.0", version))
        subprocess.run(["uv", "lock", "--offline", "--project", str(source)], check=True)

    try:
        # r1 is built from one lock and r2 and r3 from another.

        source = prov.locked_project(tmp_path / "hello")
        daemon.deploy("hello", source, "--retain", "0")
        bump(source, "0.0.1")
        daemon.deploy("hello", source, "--retain", "0")
        daemon.deploy("hello", source, "--retain", "0")

        effective = daemon.muructl("deployment", "show", "--effective").stdout
        assert "node: [daemon.uv_cache] mode = keep (daemon configuration)" in effective
        assert "node: [daemon.uv_cache] max_size = none (default)" in effective, effective

        listed = json.loads(daemon.muructl("cache", "list", "daemon", "--json").stdout)
        entry = by_name(listed["daemon"])["uv-cache/daemon"]
        assert 0 < entry["only"] <= entry["size"], entry
        assert "only in the cache, " in daemon.muructl("cache", "list", "daemon").stdout

        # With keep nothing is cleaned when r1 goes; by hand, what r1's
        # lock named and no kept lock does is cleaned, once.

        assert uv_plan(daemon, "--uv", "--dry-run")["detail"] == "unused entries"
        daemon.muructl("release", "remove", "hello@r1", "--yes")
        assert uv_plan(daemon, "--uv", "--dry-run")["detail"] == "the package hello by lock"
        cleaned = uv_plan(daemon, "--uv", "--yes")
        assert cleaned["detail"] == "the package hello by lock" and not cleaned.get("error")
        assert uv_plan(daemon, "--uv", "--dry-run")["detail"] == "unused entries"

        # With prune the removal cleans it, and over max_size the cache
        # is cleaned whole after a build.

        bounded = "\n[daemon.uv_cache]\nmode = 'prune'\nmax_size = '32KB'\n"
        config.write_text(listener + tools + bounded)
        daemon.muructl("daemon", "reload")
        bump(source, "0.0.2")
        daemon.deploy("hello", source, "--retain", "0")
        daemon.deploy("hello", source, "--retain", "0")
        daemon.muructl("release", "remove", "hello@r2", "--yes")
        deadline = time.monotonic() + 20

        while uv_plan(daemon, "--uv", "--dry-run")["detail"] != "unused entries":
            assert time.monotonic() < deadline, daemon.log()
            time.sleep(0.1)

        write(cache / "junk/blob", b"x" * 256 * 1024)
        daemon.deploy("hello", source, "--retain", "0")
        daemon.wait_for_log("over max_size = 32KB (subject=uv-cache/daemon)")
        assert not (cache / "junk").exists()
        assert daemon.request("/").status == 200

        # A cache for each build goes when the build ends.

        config.write_text(listener + tools + "\n[daemon.uv_cache]\nmode = 'per-build'\n")
        daemon.muructl("daemon", "reload")
        write(cache / "junk/blob", b"x" * 256 * 1024)
        daemon.deploy("hello", source, "--retain", "0")
        built = sorted(path.name for path in (state / "envs/hello").iterdir())
        assert not [name for name in built if name.startswith(".")], built
        assert (cache / "junk").exists(), "the shared cache is left as it was"
    finally:
        daemon.stop()

    # A cache whose last whole clean is older than max_age is cleaned
    # whole as the daemon starts.

    with sqlite3.connect(state / "muru.sqlite") as store:
        store.execute("UPDATE node_state SET value = '1' WHERE key = 'uv_cache_cleaned:daemon'")

    aged = "\n[daemon.uv_cache]\nmax_age = '1d'\n"
    again = start_daemon(base, config_extra=tools + aged, env=env)

    try:
        again.wait_for_log("over max_age = 1d ago (subject=uv-cache/daemon)")
        assert not (cache / "junk").exists()
    finally:
        again.stop()
