"""`muructl deploy` from a project directory (issue 1200): with no
application named it takes the project's, and it reads the `deployment`
key and the application's own table of the `muru.deploy.toml` beside the
source, which states the table in full, as an applied file does. What a
deploy cannot own (release tables, another application's table, hosts and
routes) is refused, `-f` names another file and `--no-file` reads none."""

from __future__ import annotations

import json
import shutil
import sys
from pathlib import Path

from support.daemon import SHOP, start_daemon


def test_a_deploy_takes_the_projects_application_and_reads_its_deploy_file(
    tmp_path: Path,
) -> None:
    daemon = start_daemon(tmp_path)
    project = tmp_path / "project"
    shutil.copytree(SHOP, project)
    file = project / "muru.deploy.toml"
    python = ["--python", sys.executable]

    # The project declares a place with no default, which only a binding
    # gives a directory.

    with (project / "pyproject.toml").open("a") as settings:
        settings.write("\n[tool.muru.places]\ndatasets = {}\n")

    (project / "datasets").mkdir()

    try:
        # With no name and no file the place is unbound, and the refusal
        # names the project's application.

        unbound = daemon.muructl("deploy", *python, cwd=project, check=False)
        assert unbound.returncode != 0
        assert "place datasets has no directory" in unbound.stderr, unbound.stderr

        # The file binds it, relative to where the file is, sets a
        # variable and a setting, and names the deployment.

        file.write_text(
            'deployment = "local"\n\n[app.shop]\nthreads = 5\n\n'
            '[app.shop.env]\nGREETING = "hello"\n\n'
            '[app.shop.places]\ndatasets = "datasets"\n'
        )

        plan = daemon.muructl("deploy", *python, "--dry-run", cwd=project)
        assert f"the application's table is read from {file}" in plan.stdout, plan.stdout
        assert f"datasets at {project / 'datasets'}" in plan.stdout, plan.stdout
        assert "env GREETING (muru.deploy.toml)" in plan.stdout, plan.stdout
        assert any(
            line.split() == ["threads", "=", "5", "(muru.deploy.toml)"]
            for line in plan.stdout.splitlines()
        ), plan.stdout
        assert daemon.releases("shop") == [], "a dry run changes nothing"

        deployed = daemon.muructl("deploy", *python, cwd=project)
        assert "release shop@r1 is ready and serving" in deployed.stdout, deployed.stdout

        shown = json.loads(daemon.muructl("release", "show", "shop@r1", "--json").stdout)
        assert shown["threads"] == 5, shown

        deployments = daemon.muructl("deployment", "list").stdout
        assert any(line.split()[:2] == ["local", "shop"] for line in deployments.splitlines()), (
            deployments
        )

        # The file states the settings in full: one it drops goes at the
        # next deploy, and a directory given alone is the source.

        file.write_text('deployment = "local"\n\n[app.shop.places]\ndatasets = "datasets"\n')
        again = daemon.muructl("deploy", str(project), *python)
        assert "release shop@r2 is ready and serving" in again.stdout, again.stdout
        shown = json.loads(daemon.muructl("release", "show", "shop@r2", "--json").stdout)
        assert shown["threads"] == 3, shown

        # What a deploy does not read is refused, each with what to use.

        for text, expected in [
            ("[app.blog]\nthreads = 2\n", "[app.blog] is the table of another application"),
            (
                f"[app.shop.release.r9]\nsource = '{project}'\n",
                "muructl deploy makes its own release",
            ),
            ("[host.shop]\nnames = ['shop.localhost']\n", "hosts ([host.NAME]) are not read"),
        ]:
            other = tmp_path / "other.toml"
            other.write_text(text)
            refused = daemon.muructl("deploy", *python, "-f", str(other), cwd=project, check=False)
            assert refused.returncode != 0, text
            assert expected in refused.stderr, refused.stderr
            assert "muructl apply -f" in refused.stderr, refused.stderr

        assert len(daemon.releases("shop")) == 2, "a refused file makes no release"

        # --no-file reads none, so the application keeps what the last
        # file gave it.

        without = daemon.muructl("deploy", *python, "--no-file", "--dry-run", cwd=project)
        assert "is read from" not in without.stdout, without.stdout
        assert "the deploy would be refused" not in without.stdout, without.stdout
    finally:
        daemon.stop()
