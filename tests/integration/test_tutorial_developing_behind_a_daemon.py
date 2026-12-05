"""The steps of the detour tutorial, with the tutorial's own code.

docs/tutorials/developing-behind-a-daemon.md includes the release under
docs/tutorials/code/detour/v1 and the two edits beside it, and this test
takes the page's steps with them: a deploy, a detour of a copy opened
and previewed from the project directory, the edit and its reload, the
traceback, the fix and Ctrl-C, so a change that breaks one fails here
rather than for a reader.
"""

from __future__ import annotations

import os
import shutil
import signal
import subprocess
import sys
import time
from pathlib import Path

from support import server as support
from support.daemon import Daemon, start_daemon, tutorial_site

CODE = support.ROOT / "docs" / "tutorials" / "code" / "detour"


def page(daemon: Daemon, path: str = "/", **headers: str) -> str:
    """The page a request is answered with, which must be served."""

    response = daemon.request(path, headers=headers)
    assert response.status == 200, response.body
    return response.body.decode()


def wait_for(log: Path, text: str, process: subprocess.Popen[bytes]) -> None:
    """Wait until the detour's output says `text`."""

    deadline = time.monotonic() + 60

    while time.monotonic() < deadline:
        if text in log.read_text(errors="replace"):
            return

        assert process.poll() is None, log.read_text(errors="replace")
        time.sleep(0.1)

    raise AssertionError(f"the detour never said {text!r}:\n{log.read_text(errors='replace')}")


def test_the_developing_behind_a_daemon_tutorial(tmp_path: Path) -> None:
    site = tutorial_site(tmp_path, CODE)
    (tmp_path / "daemon").mkdir()
    daemon = start_daemon(tmp_path / "daemon", config_extra="[daemon]\ndetours = true\n")
    detour = None

    try:
        # Deploy the release.

        # The page names the directory alone: the application is the
        # one its pyproject.toml names.

        daemon.muructl("deploy", str(site / "v1"), "--python", sys.executable)
        assert "Served by welcome@r1" in page(daemon)

        # Open a detour of a copy from the project directory, with
        # --chdir, as the page does, with its files in the daemon's run
        # directory, as a user's run beside a user daemon has them, so
        # commands from the project directory find both. The project's
        # pyproject.toml is the one uv init --bare writes; the checkout's
        # app names the application, so the command names none.

        (site / "pyproject.toml").write_text('[project]\nname = "welcome"\nversion = "0.1.0"\n')
        work = site / "work"
        shutil.copytree(site / "v1", work)
        here = {**os.environ, "MURU_RUN_DIR": str(daemon.run_dir)}
        muructl = support.muructl_path()
        assert muructl is not None
        log = tmp_path / "detour.out"

        with log.open("wb") as output:
            detour = subprocess.Popen(
                [str(muructl), "detour", "run", "--chdir", "work", "--toolbar"],
                cwd=site,
                env=here,
                stdout=output,
                stderr=subprocess.STDOUT,
            )

        wait_for(log, "watching", detour)

        # A preview reaches the detour, which names its own release, with
        # the toolbar; every other client still gets the deployed release.

        header = subprocess.run(
            [str(muructl), "preview", "--header"],
            cwd=site,
            env=here,
            capture_output=True,
            text=True,
            check=True,
        ).stdout.strip()
        name, value = header.split(": ", 1)
        release = value.split(".")[0]
        assert name == "Muru-Preview" and release.startswith("dev-"), header
        preview = {"Muru-Preview": value}
        previewed = page(daemon, **preview)
        assert f"Served by welcome@{release}" in previewed
        assert 'data-detour="preview"' in previewed
        assert "Served by welcome@r1" in page(daemon)

        # The edit reloads the run, and the detour keeps its release.

        shutil.copy(CODE / "named.py", work / "app.py")
        wait_for(log, "switched to release r2", detour)
        named = page(daemon, "/?name=Ada", **preview)
        assert "Welcome, Ada" in named and f"Served by welcome@{release}" in named

        # With no name the run's traceback reaches the client; the fix
        # reloads again.

        failed = daemon.request("/", headers={**preview, "Accept": "text/html"})
        assert failed.status == 500
        assert b"KeyError" in failed.body
        shutil.copy(CODE / "fixed.py", work / "app.py")
        wait_for(log, "switched to release r3", detour)
        assert "Welcome, visitor" in page(daemon, **preview)

        # Ctrl-C closes the detour, and the preview is back on the
        # deployed release.

        detour.send_signal(signal.SIGINT)
        assert detour.wait(timeout=30) == 0, log.read_text(errors="replace")
        assert "Served by welcome@r1" in page(daemon, **preview)
        assert "no detours are open" in daemon.muructl("detour", "list").stdout
    finally:
        if detour is not None and detour.poll() is None:
            detour.kill()
            detour.wait()

        daemon.stop()
