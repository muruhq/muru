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

        # A cap the file changes is the one the release is held to, by the
        # dry run as by the deploy (issue 1428).

        settings = project / "pyproject.toml"
        settings.write_text(
            settings.read_text().replace("[tool.muru]\n", "[tool.muru]\nmax_body_size = '20MB'\n")
        )
        capped = tmp_path / "capped.toml"
        capped.write_text(
            'deployment = "local"\n\n[app.shop.limits]\nmax_body_size = "5MB"\n\n'
            f"[app.shop.places]\ndatasets = '{project / 'datasets'}'\n"
        )
        lowered = (
            "the release asks for max_body_size 20MB; lowered to the cap of 5MB (application "
            "shop's limits)"
        )
        command = ["deploy", str(project), *python, "-f", str(capped)]
        planned = daemon.muructl(*command, "--dry-run", "--json").stdout
        assert json.loads(planned)["lowered"] == [lowered], planned
        assert '"text": "5MB"' in planned, planned
        assert f"muru: warning: {lowered}" in daemon.muructl(*command).stderr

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

        assert len(daemon.releases("shop")) == 3, "a refused file makes no release"

        # --no-file reads none, so the application keeps what the last
        # file gave it.

        without = daemon.muructl("deploy", *python, "--no-file", "--dry-run", cwd=project)
        assert "is read from" not in without.stdout, without.stdout
        assert "the deploy would be refused" not in without.stdout, without.stdout
    finally:
        daemon.stop()


def test_a_deploy_with_no_key_uses_a_deployment_of_the_applications_name(
    tmp_path: Path,
) -> None:
    # Issues 1223 and 1222: a deploy whose file has no deployment key, or
    # that reads no file, puts the application in a deployment of its own
    # name, as an apply of the same file does; an application a named
    # deployment owns stays there; and a deploy from another directory
    # than the serving release's makes the next release with no warning
    # (issue 1279).

    daemon = start_daemon(tmp_path)
    python = ["--python", sys.executable]
    shop = tmp_path / "shop"
    blog = tmp_path / "blog"
    feature = tmp_path / "shop-feature"

    for project in (shop, blog, feature):
        shutil.copytree(SHOP, project)

    (shop / "muru.deploy.toml").write_text("[app.shop]\nthreads = 2\n")

    def deployments() -> dict[str, list[str]]:
        listed = json.loads(daemon.muructl("deployment", "list", "--json").stdout)
        return {
            entry["name"]: entry.get("apps", [])
            for entry in listed["deployments"]
            if entry["name"] != "default" or entry.get("apps")
        }

    try:
        # The plan and the deploy name the deployment and why.

        plan = daemon.muructl("deploy", *python, "--dry-run", cwd=shop)
        assert "shop: deployment shop (automatic: the application's name)" in plan.stdout, plan
        first = daemon.muructl("deploy", *python, cwd=shop)
        assert "muru: shop: deployment shop (automatic: the application's name)" in first.stderr
        second = daemon.muructl("deploy", "blog", *python, "--hold", "--no-file", cwd=blog)
        assert "muru: blog: deployment blog (automatic: the application's name)" in second.stderr
        assert deployments() == {"blog": ["blog"], "shop": ["shop"]}

        # An apply of the same file is the same deployment, and its prune
        # reaches that deployment alone: it is refused for the release
        # the deploy made, and says nothing of the blog.

        applied = daemon.muructl(
            "apply", "-f", str(shop / "muru.deploy.toml"), "--prune", "--dry-run", check=False
        )
        assert "shop@r1 serves and the files do not declare it" in applied.stdout, applied.stdout
        assert (
            "muru: deployment shop (automatic: the file declares only the application shop)"
        ) in applied.stdout, applied.stdout
        assert "blog" not in applied.stdout, applied.stdout

        # A second deploy keeps the deployment, and so does one from
        # another directory, which warns of nothing, in the plan as well.

        again = daemon.muructl("deploy", *python, cwd=shop)
        assert "muru: shop: deployment shop (kept)" in again.stderr, again.stderr
        assert "warning" not in again.stderr, again.stderr

        plan = daemon.muructl("deploy", *python, "--dry-run", cwd=feature)
        assert "warning" not in plan.stderr, plan.stderr
        elsewhere = daemon.muructl("deploy", *python, cwd=feature)
        assert "muru: shop: deployment shop (kept)" in elsewhere.stderr, elsewhere.stderr
        assert "warning" not in elsewhere.stderr, elsewhere.stderr

        # An application that app set made is default's until its first
        # deploy, which moves it and says so; app set still works on it.

        daemon.muructl("app", "set", "notes", "--env", "MODE=draft")
        moved = daemon.muructl("deploy", "notes", *python, "--hold", "--no-file", cwd=blog)
        assert "muru: note: app notes moves from the deployment default to notes" in moved.stderr
        assert deployments()["notes"] == ["notes"]
        daemon.muructl("app", "set", "notes", "--env", "MODE=live")

        # An application a file declares under a deployment key stays in
        # that deployment at a deploy with no key, and a deploy whose
        # file names another is refused.

        site = tmp_path / "site.toml"
        site.write_text('deployment = "site"\n\n[app.blog]\n')
        taken = daemon.muructl("apply", "-f", str(site))
        assert "app blog moves from the deployment blog to site" in taken.stdout, taken.stdout
        kept = daemon.muructl("deploy", "blog", *python, "--hold", "--no-file", cwd=blog)
        assert "muru: blog: deployment site (kept: site declares it)" in kept.stderr, kept.stderr
        (blog / "muru.deploy.toml").write_text('deployment = "web"\n')
        refused = daemon.muructl("deploy", "blog", *python, "--hold", cwd=blog, check=False)
        assert refused.returncode != 0
        assert "app blog belongs to the deployment site" in refused.stderr, refused.stderr

        # A prune that would take from default is refused unless it names
        # default.

        hosts = tmp_path / "hosts.toml"
        hosts.write_text('[host.main]\nnames = ["main.test"]\n')
        daemon.muructl("apply", "-f", str(hosts))
        hosts.write_text('[host.other]\nnames = ["other.test"]\n')
        refused = daemon.muructl("apply", "-f", str(hosts), "--prune", check=False)
        assert refused.returncode == 1
        assert (
            "--prune would remove from the deployment default: host main; give the file a "
            "deployment key, or say --prune=default"
        ) in refused.stdout, refused.stdout
        pruned = daemon.muructl("apply", "-f", str(hosts), "--prune=default")
        assert "remove-host" in pruned.stdout, pruned.stdout
    finally:
        daemon.stop()
