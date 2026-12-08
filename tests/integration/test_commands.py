"""Commands an application declares (design specification section 9.12):
listed with their inputs and last runs, run by name with inputs checked,
secret inputs kept out of events, callables called, and exclusive
commands and timeouts enforced."""

from __future__ import annotations

import json
import subprocess
import sys
import textwrap
import time
from pathlib import Path

from support import server as support
from support.daemon import Daemon, start_daemon

PYPROJECT = """
[project]
name = "ops"
version = "0.1.0"

[tool.muru]
entrypoint = "app:application"
processes = 1

[tool.muru.places]
workdir = {}

[tool.muru.commands.greet]
description = "Say hello"
run = [
    "python", "-c",
    "import os, sys; print('hello', sys.argv[1], os.environ['SECRET_WORD'])",
    "${input:who}",
]
env = { SECRET_WORD = { input = "word" } }
inputs.who = { required = true, pattern = "[a-z]+", description = "Whom to greet" }
inputs.word = { secret = true }

[tool.muru.commands.token]
run = [
    "python", "-c",
    "import os, sys; print(os.environ['TOKEN'], open(os.environ['COPY_FILE']).read(), sys.argv[1])",
    "${input:who}",
]
inputs.who = { default = "nobody" }

[tool.muru.commands.token.env]
TOKEN = { secret = "word" }
COPY = { secret = "word", as = "file" }

[tool.muru.commands.backup]
call = "ops:backup"
inputs.target = { default = "s3://backups" }
inputs.label = {}

[tool.muru.commands.slow]
run = ["python", "-c", "import time; print('up', flush=True); time.sleep(60)"]
exclusive = true
timeout = "2s"

[tool.muru.commands.hold]
run = ["python", "-c", "import time; print('up', flush=True); time.sleep(60)"]

[tool.muru.commands.long]
run = [
    "python", "-c",
    "import sys, time; print('first', flush=True); time.sleep(8); print('last'); sys.exit(3)",
]

[tool.muru.commands.pool]
run = ["sh", "pool.sh", "${input:file}"]
inputs.file = { required = true }

[tool.muru.commands.stubborn]
run = ["sh", "-c", "trap 'echo stopping' TERM; echo up; while :; do sleep 0.1; done"]
stop_timeout = "3s"
"""

APP = """
def application(environ, start_response):
    start_response("200 OK", [("Content-Type", "text/plain")])
    return [b"ok"]
"""

# A worker's main process with a member of its session: each notes the
# SIGTERM it gets, the main process taking half a second to stop.

POOL = """trap 'echo command >> "$1"; sleep 0.5; echo command-done >> "$1"; exit 0' TERM
sh -c 'trap "echo member >> \\"$1\\"; exit 0" TERM; echo up >> "$1"; while :; do sleep 0.1; done' \\
    member "$1" &
while :; do sleep 0.1; done
"""

OPS = """
import os


def backup(target, label="none"):
    print("backing up to", target, "as", label, "for", os.environ["MURU_COMMAND"])
    return 0 if target.startswith("s3://") else 4
"""


def config(tmp_path: Path) -> str:
    """The daemon's configuration: the store the commands' secrets are in,
    by the names the project gives them, and the directory of the place
    the project declares."""

    return (
        f"[places]\nworkdir = '{tmp_path / 'workdir'}'\n\n"
        "[secrets.store.local]\nkind = 'file'\nwritable = true\n\n"
        "[secrets.default]\nstore = 'local'\nkey = '${secret:name}'\n"
    )


def deployed(tmp_path: Path) -> Daemon:
    project = tmp_path / "ops"
    project.mkdir()
    (project / "pyproject.toml").write_text(textwrap.dedent(PYPROJECT))
    (project / "app.py").write_text(APP)
    (project / "ops.py").write_text(OPS)
    (project / "pool.sh").write_text(POOL)
    (tmp_path / "workdir").mkdir()
    (tmp_path / "daemon").mkdir()
    daemon = start_daemon(tmp_path / "daemon", config_extra=config(tmp_path))

    # Issue 1228: a deploy is refused while a secret the project names
    # has no value, a command's among them, so it is set first.

    daemon.muructl("secret", "set", "local", "word", stdin="from-the-store")
    assert daemon.deploy("ops", project) == "muru: release ops@r1 is ready and serving"
    return daemon


def test_declared_commands_run_with_their_inputs(tmp_path: Path) -> None:
    daemon = deployed(tmp_path)

    try:
        listed = daemon.muructl("command", "list", "ops").stdout
        assert "greet: Say hello" in listed, listed
        assert "input who (required, matching [a-z]+): Whom to greet" in listed, listed
        assert "input word (secret)" in listed, listed
        assert "call: ops:backup" in listed, listed
        assert "timeout 2s, one run at a time" in listed, listed

        ran = daemon.muructl(
            "command", "run", "ops", "greet", "--input", "who=bob", "--input", "word=swordfish"
        )
        assert ran.stdout.strip() == "hello bob swordfish", ran

        # The secret's value is in no event.

        events = daemon.muructl("events").stdout
        assert "greet: started" in events and "who=bob, word=***" in events, events
        assert "swordfish" not in events

        # Inputs are checked before anything runs.

        missing = daemon.muructl("command", "run", "ops", "greet", check=False)
        assert missing.returncode != 0
        assert "greet needs the input who" in missing.stderr, missing.stderr

        bad = daemon.muructl("command", "run", "ops", "greet", "--input", "who=Bob", check=False)
        assert '"Bob" does not match [a-z]+' in bad.stderr, bad.stderr

        unknown = daemon.muructl("command", "run", "ops", "nothing", check=False)
        assert (
            "ops@r1 has no command named nothing; it declares backup, greet, hold, long, pool, "
            "slow, stubborn, token" in (unknown.stderr)
        )

        # A value can come from standard input, or from a secret store
        # without passing through the caller at all.

        piped = daemon.muructl(
            "command",
            "run",
            "ops",
            "greet",
            "--input",
            "who=amy",
            "--input-stdin",
            "word",
            stdin="from-stdin\n",
        )
        assert piped.stdout.strip() == "hello amy from-stdin", piped

        daemon.muructl("secret", "set", "local", "word", stdin="from-the-store")
        stored = daemon.muructl(
            "command",
            "run",
            "ops",
            "greet",
            "--input",
            "who=sam",
            "--secret-input",
            "word=local/word",
        )
        assert stored.stdout.strip() == "hello sam from-the-store", stored

        # Issue 1034: a command's own env takes a secret as any env
        # table does, in the variable or as a file that goes when the
        # run ends, and its value is in no event.

        own = daemon.muructl("command", "run", "ops", "token", "--input", "who=kim")
        assert own.stdout.strip() == "from-the-store from-the-store kim", own
        events = daemon.muructl("events").stdout
        assert "token: started" in events and "from-the-store" not in events, events
        delivered = list((tmp_path / "daemon" / "state").rglob("COPY"))
        assert delivered == [], delivered

        # Issue 1038: a run refused while it is prepared, here because a
        # place's directory has gone, leaves nothing of what was
        # delivered for it, however far its preparation went.

        (tmp_path / "workdir").rmdir()
        refused = daemon.muructl("command", "run", "ops", "token", check=False)
        assert refused.returncode != 0, refused
        assert "place workdir: the directory" in refused.stderr, refused.stderr
        delivered = list((tmp_path / "daemon" / "state").rglob("COPY"))
        assert delivered == [], delivered
        runs = daemon.files_dir / "c"
        assert not runs.exists() or list(runs.iterdir()) == [], list(runs.iterdir())
        (tmp_path / "workdir").mkdir()

        # The list says how each command last went.

        listed = daemon.muructl("command", "list", "ops", "--json").stdout
        commands = {command["name"]: command for command in json.loads(listed)["commands"]}
        assert commands["greet"]["last_run"]["ok"] is True, commands
        assert commands["greet"]["last_run"]["release"] == "r1"
        assert commands["backup"].get("last_run") is None
    finally:
        daemon.stop()


def test_a_callable_is_called_with_the_inputs(tmp_path: Path) -> None:
    daemon = deployed(tmp_path)

    try:
        ran = daemon.muructl("command", "run", "ops", "backup")
        assert ran.stdout.strip() == "backing up to s3://backups as none for backup", ran

        ran = daemon.muructl(
            "command",
            "run",
            "ops",
            "backup",
            "--input",
            "target=/tmp/x",
            "--input",
            "label=b1",
            check=False,
        )
        assert ran.returncode == 4, ran
        assert "backing up to /tmp/x as b1" in ran.stdout, ran
        assert "muru: the command exited with status 4" in ran.stderr, ran
    finally:
        daemon.stop()


def test_exclusive_commands_run_one_at_a_time_and_time_out(tmp_path: Path) -> None:
    daemon = deployed(tmp_path)
    muructl = support.muructl_path()
    assert muructl is not None
    socket = str(daemon.run_dir / "admin.sock")

    try:
        first = subprocess.Popen(
            [str(muructl), "command", "run", "ops", "slow", "--socket", socket],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        assert first.stdout is not None
        assert first.stdout.readline().strip() == "up"

        second = daemon.muructl("command", "run", "ops", "slow", check=False)
        assert "slow runs one at a time for ops, and run " in second.stderr, second

        # The first runs past its timeout and is stopped; then the
        # command may run again.

        _, stderr = first.communicate(timeout=30)
        assert first.returncode == 143, (first.returncode, stderr)
        assert "stopped because it ran past its timeout of 2s" in stderr, stderr

        deadline = time.monotonic() + 10

        while True:
            again = daemon.muructl("command", "run", "ops", "slow", "--json", check=False)

            if "one at a time" not in again.stdout:
                break

            assert time.monotonic() < deadline, again
            time.sleep(0.2)

        assert json.loads(again.stdout.splitlines()[0])["line"] == "up", again.stdout

        # The daemon shutting down stops a command running under it, and
        # its caller hears how it ended.

        held = subprocess.Popen(
            [str(muructl), "command", "run", "ops", "hold", "--socket", socket],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        assert held.stdout is not None
        assert held.stdout.readline().strip() == "up"
        daemon.stop()
        _, stderr = held.communicate(timeout=30)
        assert held.returncode == 143, (held.returncode, stderr)
        assert "stopped because the daemon shut down" in stderr, stderr
    finally:
        daemon.stop()


def test_a_detached_run_outlives_its_caller_and_a_daemon_restart(tmp_path: Path) -> None:
    daemon = deployed(tmp_path)

    try:
        started = daemon.muructl("command", "run", "ops", "long", "--detach").stdout
        run = int(started.split("started run ")[1].split(";")[0])
        listed = json.loads(daemon.muructl("command", "runs", "ops", "long", "--json").stdout)
        assert [(r["run"], r["under_way"], r["detached"]) for r in listed["runs"]] == [
            (run, True, True)
        ]

        # The daemon detaches and a new one takes the run over while it
        # is still under way.

        daemon.stop(shutdown=False)
        runs = daemon.files_dir / "c"
        (own,) = runs.iterdir()
        left = runs / "left-0"
        left.mkdir()
        (left / "TOKEN").write_text("left by a daemon that was killed")
        daemon = start_daemon(
            tmp_path / "daemon",
            run_dir=daemon.run_dir,
            listeners=daemon.listeners,
            config_extra=config(tmp_path),
        )
        status = json.loads(daemon.muructl("command", "status", str(run), "--json").stdout)
        assert status["under_way"], status

        # Issue 1038: the daemon that starts removes the directory of a
        # run that is over, which holds its secret files, and leaves
        # that of the run it took over.

        assert list(runs.iterdir()) == [own], list(runs.iterdir())

        # The release's log is rotated while the run writes to it: its
        # relay opens the new file, so its last line lands there.

        rotated = json.loads(daemon.muructl("logs", "rotate", "ops@r1", "--json").stdout)
        assert rotated["logs"][0]["error"] == "", rotated

        # Its end is recorded with its exit status, and its output is in
        # its own file with the time on every line.

        deadline = time.monotonic() + 30

        while status["under_way"]:
            assert time.monotonic() < deadline, status
            time.sleep(0.5)
            status = json.loads(daemon.muructl("command", "status", str(run), "--json").stdout)

        assert (status["exit_code"], status["ok"], status["trigger"]) == (3, False, "manual")
        assert status["message"].startswith("exited with status 3 after "), status
        output = daemon.muructl("command", "logs", str(run)).stdout.splitlines()
        lines = [line.split(" ", 1)[1] for line in output if "muru.relay[" not in line]
        assert lines[:2] == [
            "[command long] first",
            "[command long] last",
        ], output
        assert all(line[:4].isdigit() and line[23] == "Z" for line in output), output
        release_log = daemon.muructl("logs", "ops").stdout
        assert "[command long] last" in release_log, release_log
        assert "[command long] first" not in release_log, release_log

        # Issue 1016: a stopped detached run's own process gets SIGTERM,
        # and the rest of its session only once it has gone.

        def detached(*arguments: str) -> int:
            started = daemon.muructl("command", "run", "ops", *arguments, "--detach").stdout
            return int(started.split("started run ")[1].split(";")[0])

        def ended(run: int) -> tuple[float, dict[str, object]]:
            stopped = time.monotonic()
            daemon.muructl("command", "stop", str(run))

            while True:
                status = json.loads(daemon.muructl("command", "status", str(run), "--json").stdout)

                if not status["under_way"]:
                    return time.monotonic() - stopped, status

                assert time.monotonic() < stopped + 30, status
                time.sleep(0.2)

        heard = tmp_path / "heard"
        pool = detached("pool", "--input", f"file={heard}")
        deadline = time.monotonic() + 30

        while "up" not in (heard.read_text() if heard.exists() else ""):
            assert time.monotonic() < deadline, "the pool never started"
            time.sleep(0.1)

        _, status = ended(pool)
        assert status["exit_code"] == 0, status
        assert heard.read_text() == "up\ncommand\ncommand-done\nmember\n"

        # Issue 997: a detached run past SIGTERM is killed once its own
        # stop_timeout has passed, which its record keeps.

        stubborn = detached("stubborn")
        deadline = time.monotonic() + 30

        while (
            "[command stubborn] up" not in daemon.muructl("command", "logs", str(stubborn)).stdout
        ):
            assert time.monotonic() < deadline, "the stubborn command never started"
            time.sleep(0.1)

        took, status = ended(stubborn)
        assert status["exit_code"] == 137, status
        assert 2.9 <= took < 9, (took, status)

        # Removing the application takes the runs' output with it.

        logs = tmp_path / "daemon" / "logs" / "apps" / "ops"
        assert (logs / "commands" / "long" / f"{run}.log").is_file()
        daemon.muructl("app", "remove", "ops", "--yes")
        assert not logs.exists(), sorted(logs.rglob("*"))
    finally:
        daemon.stop()


SCHEDULED = """
[project]
name = "ops"
version = "0.1.0"

[tool.muru]
entrypoint = "app:application"
processes = 1

[tool.muru.commands.warm]
run = ["python", "-c", "print('warmed')"]
timeout = "1m"
schedule = { at_boot = true }

[tool.muru.commands.nightly]
run = ["python", "-c", "import time; print('up', flush=True); time.sleep(120)"]
timeout = "3m"
schedule = { cron = "* * * * *" }
"""


def test_schedules_run_at_the_daemons_start_and_skip_a_run_due_while_one_is_under_way(
    tmp_path: Path,
) -> None:
    project = tmp_path / "ops"
    project.mkdir()
    (project / "pyproject.toml").write_text(textwrap.dedent(SCHEDULED))
    (project / "app.py").write_text(APP)
    (tmp_path / "daemon").mkdir()
    daemon = start_daemon(tmp_path / "daemon")

    def runs(name: str) -> list[dict]:
        listed = daemon.muructl("command", "runs", "ops", name, "--json").stdout
        return json.loads(listed).get("runs", [])

    def wait_for(what: str, condition, timeout: float = 90) -> None:  # type: ignore[no-untyped-def]
        deadline = time.monotonic() + timeout

        while not condition():
            assert time.monotonic() < deadline, what
            time.sleep(0.5)

    try:
        assert daemon.deploy("ops", project) == "muru: release ops@r1 is ready and serving"
        listed = daemon.muructl("command", "list", "ops").stdout
        assert "schedule: when the daemon starts" in listed, listed
        assert "schedule: * * * * *; next " in listed, listed

        # A daemon that starts from nothing, after a shutdown, runs warm
        # with the trigger schedule.

        daemon.stop(shutdown=True)
        daemon = start_daemon(tmp_path / "daemon", run_dir=daemon.run_dir, port=daemon.port)
        wait_for("warm to run", lambda: runs("warm") and not runs("warm")[0]["under_way"], 30)
        warm = runs("warm")[0]
        assert (warm["trigger"], warm["requested_by"], warm["ok"]) == ("schedule", "daemon", True)

        # A run of nightly by hand is under way when the schedule is due,
        # so the scheduled run is skipped, naming it.

        started = daemon.muructl("command", "run", "ops", "nightly", "--detach").stdout
        held = int(started.split("started run ")[1].split(";")[0])
        wait_for(
            "the scheduled run to be skipped",
            lambda: f"since run {held} is under way" in daemon.muructl("events").stdout,
        )
        assert [run["run"] for run in runs("nightly")] == [held]
        daemon.muructl("command", "stop", str(held))

        # A daemon that takes over from one that detached does not run it.

        daemon.stop(shutdown=False)
        daemon = start_daemon(tmp_path / "daemon", run_dir=daemon.run_dir, port=daemon.port)
        time.sleep(2)
        assert len(runs("warm")) == 1
    finally:
        daemon.stop()


GATED = """
[project]
name = "ops"
version = "0.1.0"

[tool.muru]
entrypoint = "app:application"
processes = 1

[tool.muru.commands.migrate]
run = [
    "python", "-c",
    "import os, sys; print('migrating'); sys.exit(0 if os.path.exists('fork-ok') else 1)",
]
timeout = "1m"
before_fork = true

[tool.muru.commands.contract]
run = [
    "python", "-c",
    "import os, sys; print('contracting'); sys.exit(0 if os.path.exists('promote-ok') else 1)",
]
timeout = "1m"
before_promote = true
"""


def test_gates_run_once_a_release_before_its_fork_and_before_a_promotion(tmp_path: Path) -> None:
    project = tmp_path / "ops"
    project.mkdir()
    (project / "pyproject.toml").write_text(textwrap.dedent(GATED))
    (project / "app.py").write_text(APP)
    (tmp_path / "daemon").mkdir()
    daemon = start_daemon(tmp_path / "daemon")

    def runs(name: str) -> list[dict]:
        listed = daemon.muructl("command", "runs", "ops", name, "--json").stdout
        return json.loads(listed).get("runs", [])

    def gates(release: str) -> list[tuple[str, str]]:
        shown = json.loads(daemon.muructl("release", "show", release, "--json").stdout)
        return [(gate["name"], gate["stage"]) for gate in shown.get("gates", [])]

    try:
        # The release's start runs migrate once the host has preloaded,
        # and records that it passed.

        (project / "fork-ok").touch()
        assert daemon.deploy("ops", project) == "muru: release ops@r1 is ready and serving"
        assert gates("ops@r1") == [("migrate", "before_fork")]
        assert [(r["trigger"], r["ok"]) for r in runs("migrate")] == [("gate:before_fork", True)]
        assert "[command migrate] migrating" in daemon.muructl("logs", "ops@r1").stdout

        # A held release passes its own before_fork gate; a promotion to it
        # runs contract first, and stops when contract fails.

        assert daemon.deploy("ops", project, "--hold").startswith("muru: release ops@r2 is ready")
        refused = daemon.muructl("rollout", "bluegreen", "ops@r2", check=False)
        assert refused.returncode != 0
        assert "the before_promote gate contract exited with status 1" in refused.stderr, refused
        serving = [r["release"] for r in daemon.releases("ops") if r["serving"] == "yes"]
        assert serving == ["ops@r1"], daemon.releases("ops")

        (project / "promote-ok").touch()
        daemon.muructl("rollout", "bluegreen", "ops@r2")
        assert gates("ops@r2") == [("migrate", "before_fork"), ("contract", "before_promote")]

        # A host started again skips a gate its release has passed.

        (project / "fork-ok").unlink()
        daemon.stop(shutdown=True)
        daemon = start_daemon(tmp_path / "daemon", run_dir=daemon.run_dir, port=daemon.port)
        deadline = time.monotonic() + 30

        while daemon.get("/").status != 200:
            assert time.monotonic() < deadline, daemon.releases("ops")
            time.sleep(0.2)

        assert len(runs("migrate")) == 2

        # A new release whose gate fails does not start.

        failed = daemon.muructl(
            "deploy", "ops", str(project), "--python", sys.executable, check=False
        )
        assert failed.returncode != 0
        assert "the before_fork gate migrate exited with status 1" in failed.stderr, failed
    finally:
        daemon.stop()
