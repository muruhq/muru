"""`--strict` on the commands that only check or plan (issue 1423).

`muructl deploy --dry-run`, `muructl apply --dry-run` and `muructl daemon
config check` exit with 1 for any warning when given `--strict`, and as
they do without it otherwise.
"""

from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path

from support import server as support
from support.daemon import start_daemon

ONE = "muru: --strict: 1 warning is treated as an error"
TWO = "muru: --strict: 2 warnings are treated as errors"

# A condition a daemon takes and warns of: nothing keeps it from flapping.

FLAPS = "[condition.busy]\nwhen = \"queue_depth{app='shop'} > 5\"\n"
FLAPS += "clear_when = \"queue_depth{app='shop'} < 5\"\n"
STEADY = FLAPS.replace("< 5", "< 2")


def last_line(completed: subprocess.CompletedProcess[str]) -> str:
    lines = completed.stderr.splitlines()
    return lines[-1] if lines else ""


def test_strict_fails_a_dry_run_or_a_check_for_a_warning(tmp_path: Path) -> None:
    daemon = start_daemon(tmp_path, listeners=[(support.free_port(), False)])

    def run(code: int, *arguments: str) -> subprocess.CompletedProcess[str]:
        completed = daemon.muructl(*arguments, check=False)
        assert completed.returncode == code, (arguments, completed.stdout, completed.stderr)
        return completed

    try:
        # An apply: changes planned are still 2, a warning is 1 with
        # changes planned and without, and an error is 1 with no line
        # about --strict, which is not why.

        flaps, steady, broken = (tmp_path / f"{name}.toml" for name in ("flaps", "steady", "bad"))
        flaps.write_text(FLAPS)
        steady.write_text(STEADY)
        broken.write_text(FLAPS + "\n[[route]]\nhost = 'none'\napp = 'none'\n")

        def plan(code: int, file: Path, *extra: str) -> subprocess.CompletedProcess[str]:
            return run(code, "apply", "-f", str(file), "--dry-run", *extra)

        assert "--strict" not in plan(2, steady, "--strict").stderr
        assert "--strict" not in plan(2, flaps).stderr
        assert last_line(plan(1, flaps, "--strict")) == ONE
        assert "--strict" not in plan(1, broken, "--strict").stderr

        answered = plan(1, flaps, "--strict", "--json")
        assert "no hysteresis" in json.loads(answered.stdout)["warnings"][0], answered.stdout
        assert last_line(answered) == ONE

        # The real command takes no --strict, and does nothing when given it.

        refused = run(1, "apply", "-f", str(flaps), "--strict")
        assert "--strict is for a dry run" in refused.stderr, refused.stderr
        plan(2, flaps)
        run(0, "apply", "-f", str(flaps))
        plan(0, flaps)
        assert last_line(plan(1, flaps, "--strict")) == ONE

        # A deploy: a client class nothing defines and a limit a cap
        # lowers are each a warning, as the deploy has them (issue 1426).
        # The notes of the plan are none.

        project = tmp_path / "shop"
        project.mkdir()
        (project / "app.py").write_text((support.FIXTURES / "plain_wsgi.py").read_text())
        settings = project / "pyproject.toml"
        plain = "[tool.muru]\nentrypoint = 'app:application'\n"
        settings.write_text(plain)
        deploy = ["deploy", "shop", str(project), "--python", sys.executable]

        assert "--strict" not in run(0, *deploy, "--dry-run", "--strict").stderr

        settings.write_text(
            plain + "max_body_size = '200MB'\n\n[tool.muru.groups.verified]\n"
            "match = { client_class = ['search-bot'] }\nprocesses = 1\n"
        )
        warned = run(0, *deploy, "--dry-run")
        assert "muru: warning: client class search-bot" in warned.stderr, warned.stderr
        assert "muru: warning: the release asks for max_body_size" in warned.stderr, warned.stderr
        assert last_line(run(1, *deploy, "--dry-run", "--strict")) == TWO

        answered = run(1, *deploy, "--dry-run", "--strict", "--json")
        answer = json.loads(answered.stdout)
        assert len(answer["warnings"]) == 1 and len(answer["lowered"]) == 1, answer
        assert last_line(answered) == TWO

        refused = run(1, *deploy, "--strict")
        assert "--strict is for a dry run" in refused.stderr, refused.stderr
        assert daemon.releases("shop") == []

        unusable = run(1, *deploy, "--release", "No Id", "--dry-run", "--strict")
        assert "the deploy would be refused" in unusable.stdout, unusable.stdout
        assert "--strict" not in unusable.stderr, unusable.stderr

        # An apply that adds the same release has the same warning of the
        # limit, held to the caps of its own file, and once the release is
        # recorded there is nothing more to say (issue 1428).

        settings.write_text(plain + "max_body_size = '20MB'\n")
        added = tmp_path / "added.toml"
        added.write_text(
            "[app.shop.limits]\nmax_body_size = '5MB'\n\n[app.shop.release.r1]\n"
            f"source = '{project}'\npython = '{sys.executable}'\n"
        )
        lowered = (
            "shop@r1: the release asks for max_body_size 20MB; lowered to the cap of 5MB "
            "(application shop's limits)"
        )
        assert lowered in plan(2, added).stdout
        assert last_line(plan(1, added, "--strict")) == ONE
        assert lowered in run(0, "apply", "-f", str(added)).stdout
        assert "--strict" not in plan(0, added, "--strict").stderr

        # The daemon's file, the daemon's own and one that is elsewhere.
        # set gives the same warning when it writes the file.

        config = ["daemon", "config"]
        assert "warning" not in run(0, *config, "check", "--strict").stderr
        run(1, *config, "check", str(broken), "--strict")

        elsewhere = run(0, *config, "check", str(flaps))
        assert "muru: warning: condition busy" in elsewhere.stderr, elsewhere.stderr
        assert last_line(run(1, *config, "check", str(flaps), "--strict")) == ONE

        file = tmp_path / "muru.toml"
        file.write_text(file.read_text() + "\n" + FLAPS)
        answered = run(1, *config, "check", "--strict", "--json")
        answer = json.loads(answered.stdout)
        assert answer["valid"] is True and len(answer["warnings"]) == 1, answer
        assert last_line(answered) == ONE

        changed = json.loads(
            run(0, *config, "set", "logs.access_log_query", "drop", "--json").stdout
        )
        assert "no hysteresis" in changed["warnings"][0], changed
    finally:
        daemon.stop()
