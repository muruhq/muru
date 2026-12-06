"""The steps of the detour tutorial, with the tutorial's own code.

docs/tutorials/developing-behind-a-daemon.md includes the project under
docs/tutorials/code/detour and the two edits beside it, and this test
takes the page's steps with them: a deploy as a snapshot, a detour of
the same directory opened and previewed, the edit and its reload while
the deployed release stays as it was, the traceback, the fix and
Ctrl-C, a second deploy and a rollback to the first release's code, so
a change that breaks one fails here rather than for a reader.
"""

from __future__ import annotations

import os
import shutil
import signal
import subprocess
import sys
import time
from pathlib import Path

import pytest
from support import provisioning as prov
from support import server as support
from support.daemon import Daemon, start_daemon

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
    if not prov.uv_available():
        pytest.skip("uv is needed to lock and build")

    # The project as the page makes it: its files, and a lock. The
    # network is off limits, so the runtime library comes from a wheel
    # directory, for the daemon's build and for the detour's.

    site = tmp_path / "welcome"
    site.mkdir()

    for name in ["app.py", "pyproject.toml", "muru.deploy.toml"]:
        shutil.copy(CODE / name, site / name)

    subprocess.run(
        ["uv", "lock", "--offline", "--project", str(site)], check=True, capture_output=True
    )
    wheels = prov.build_wheel(tmp_path, prov.muructl_version())
    offline = {"MURU_OFFLINE": "1", "UV_NO_GROUP": "", "UV_NO_PROGRESS": "1"}
    (tmp_path / "daemon").mkdir()
    daemon = start_daemon(
        tmp_path / "daemon",
        config_extra=(
            f"\n[daemon]\ndetours = true\n\n[tools]\noffline = true\nwheel_dir = '{wheels}'\n"
        ),
        env=offline,
    )
    detour = None

    def deploy() -> str:
        """`muructl deploy` in the project, and what it said of the
        snapshot."""

        return daemon.muructl("deploy", "--python", sys.executable, cwd=site).stderr

    try:
        # Deploy a snapshot: the page names nothing, since the project
        # is the current directory and its file asks for the snapshot.

        said = deploy()
        assert "4 file(s)" in said and ", stored" in said, said
        assert "Served by welcome@r1" in page(daemon)

        # Open a detour of the same directory, with its files in the
        # daemon's run directory, as a user's run beside a user daemon
        # has them, so commands from the project directory find both.

        here = {
            **os.environ,
            **offline,
            "MURU_RUN_DIR": str(daemon.run_dir),
            "MURU_WHEEL_DIR": str(wheels),
            "MURU_CACHE_DIR": str(tmp_path / "cache"),
        }
        muructl = support.muructl_path()
        assert muructl is not None
        log = tmp_path / "detour.out"

        with log.open("wb") as output:
            detour = subprocess.Popen(
                [str(muructl), "detour", "run", "--toolbar", "--python", sys.executable],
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

        # The edit reloads the run, and the detour keeps its release. The
        # deployed release runs its copy, which the edit did not touch.

        shutil.copy(CODE / "named.py", site / "app.py")
        wait_for(log, "switched to release r2", detour)
        named = page(daemon, "/?name=Ada", **preview)
        assert "Welcome, Ada" in named and f"Served by welcome@{release}" in named
        unchanged = page(daemon, "/?name=Ada")
        assert "<h1>Welcome</h1>" in unchanged and "Served by welcome@r1" in unchanged

        # With no name the run's traceback reaches the client; the fix
        # reloads again.

        failed = daemon.request("/", headers={**preview, "Accept": "text/html"})
        assert failed.status == 500
        assert b"KeyError" in failed.body
        shutil.copy(CODE / "fixed.py", site / "app.py")
        wait_for(log, "switched to release r3", detour)
        assert "Welcome, visitor" in page(daemon, **preview)

        # Ctrl-C closes the detour, and the preview is back on the
        # deployed release.

        detour.send_signal(signal.SIGINT)
        assert detour.wait(timeout=30) == 0, log.read_text(errors="replace")
        assert "Served by welcome@r1" in page(daemon, **preview)
        assert "no detours are open" in daemon.muructl("detour", "list").stdout

        # The change is deployed as a second snapshot, of the same four
        # files, and a rollback returns to the first release's code.

        said = deploy()
        assert "4 file(s)" in said and ", stored" in said, said
        deployed = page(daemon, "/?name=Ada")
        assert "Welcome, Ada" in deployed and "Served by welcome@r2" in deployed

        listed = daemon.muructl("release", "list", "welcome").stdout
        assert listed.count("stored sha256:") == 2, listed

        daemon.muructl("rollback", "welcome")
        back = page(daemon, "/?name=Ada")
        assert "<h1>Welcome</h1>" in back and "Served by welcome@r1" in back
    finally:
        if detour is not None and detour.poll() is None:
            detour.kill()
            detour.wait()

        daemon.stop()
