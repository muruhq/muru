"""Secrets a project names, bound by each mode (design specification
section 10.8, issue 1185).

A project names a secret and the variable that takes it. `muructl run`
and `muructl serve` bind the name to a variable or a file, or take the
variable of the same name from their own environment; a daemon binds it
to a store and key. One with no binding is refused in every mode, and no
value is in anything Muru says.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import test_serve
from support import server as support
from support.daemon import start_daemon

APP = """
import json
import os


def application(environ, start_response):
    path = os.environ.get("API_KEY_FILE")
    body = json.dumps(
        {
            "password": os.environ.get("DB_PASSWORD"),
            "key": open(path).read() if path else None,
            "home": os.environ.get("MURU_TEST_OUTSIDE"),
        }
    ).encode()
    start_response("200 OK", [("Content-Type", "application/json")])
    return [body]
"""

PROJECT = """[project]
name = '{name}'
version = '1.0.0'

[tool.muru]
entrypoint = 'secretapp:application'
processes = 1

[tool.muru.env]
DB_PASSWORD = {{ secret = 'db_password' }}
API_KEY = {{ secret = 'api_key', as = 'file' }}
{extra}"""


def write_project(directory: Path, name: str = "shop", extra: str = "") -> Path:
    directory.mkdir(parents=True, exist_ok=True)
    (directory / "secretapp.py").write_text(APP)
    (directory / "pyproject.toml").write_text(PROJECT.format(name=name, extra=extra))
    return directory


def muructl() -> str:
    path = support.muructl_path()

    if path is None:
        support.unavailable("muructl is not built (cargo build -p muructl)")

    return str(path)


def without_secrets() -> dict[str, str]:
    return {
        name: value
        for name, value in os.environ.items()
        if name not in ("DB_PASSWORD", "API_KEY_FILE", "SHOP_DB")
    }


def test_a_run_takes_a_secret_from_its_environment_or_muru_local_toml(tmp_path: Path) -> None:
    project = write_project(tmp_path / "shop", extra="\n[tool.muru.run]\nclean_env = true\n")
    key = tmp_path / "key.txt"
    key.write_text("k3y-value\n")
    command = [muructl(), "run", str(project), "--python", sys.executable]

    # With nothing bound and no variable, the run does not start.

    refused = subprocess.run(
        command, capture_output=True, text=True, env=without_secrets(), timeout=60
    )
    assert refused.returncode != 0
    assert (
        "secret api_key (API_KEY) is not bound: set API_KEY_FILE, or bind it in "
        "muru.local.toml [secrets]" in refused.stderr
    ), refused

    refused = subprocess.run(
        command,
        capture_output=True,
        text=True,
        env={**without_secrets(), "API_KEY_FILE": str(key)},
        timeout=60,
    )
    assert refused.returncode != 0
    assert (
        "secret db_password (DB_PASSWORD) is not bound: set DB_PASSWORD, or bind it in "
        "muru.local.toml [secrets]" in refused.stderr
    ), refused

    # The variable of the same name is the value, and NAME_FILE the file,
    # which reach the application though its environment is clean.

    given = {"DB_PASSWORD": "hunter2-value", "API_KEY_FILE": str(key), "MURU_TEST_OUTSIDE": "x"}
    server = support.start(None, chdir=project, workers=1, env=given)

    try:
        response = server.request("GET", "/")
        assert json.loads(response.body) == {
            "password": "hunter2-value",
            "key": "k3y-value\n",
            "home": None,
        }
        log = server.log()
        assert "secret db_password (DB_PASSWORD): from the environment" in log
        assert "secret api_key (API_KEY): API_KEY_FILE from the environment" in log
        assert "hunter2-value" not in log and "k3y-value" not in log
    finally:
        server.stop()

    # This machine's file binds the names, an option over it, and
    # --print-config names each binding and no value.

    (project / "muru.local.toml").write_text(
        f"[secrets]\ndb_password = {{ env = 'OTHER' }}\napi_key = {{ file = '{key}' }}\n"
    )
    printed = subprocess.run(
        [*command, "--print-config", "--secret", "db_password=env:SHOP_DB"],
        capture_output=True,
        text=True,
        env={**without_secrets(), "SHOP_DB": "hunter2-value"},
        check=True,
    )
    assert "secret db_password (DB_PASSWORD): the variable SHOP_DB (--secret)." in printed.stdout
    assert f"secret api_key (API_KEY): the file {key} (muru.local.toml)." in printed.stdout
    assert "hunter2-value" not in printed.stdout + printed.stderr

    server = support.start(
        None, chdir=project, workers=1, env={"OTHER": "from-other"}, args=["--no-clean-env"]
    )

    try:
        report = json.loads(server.request("GET", "/").body)
        assert report["password"] == "from-other"
        assert report["key"] == "k3y-value\n"
    finally:
        server.stop()


def test_a_serve_binds_a_secret_to_a_variable_or_a_mounted_file(tmp_path: Path) -> None:
    project = write_project(tmp_path / "shop")
    mounted = tmp_path / "run" / "secrets"
    mounted.mkdir(parents=True)
    (mounted / "api-key").write_text("k3y-value")
    (project / "muru.serve.toml").write_text(
        f"[secrets]\napi_key = {{ file = '{mounted / 'api-key'}' }}\n"
    )

    # The file is bound and the password is not: serve does not start.

    refused = subprocess.run(
        [
            muructl(),
            "serve",
            "--chdir",
            str(project),
            "--python",
            sys.executable,
            "--run-dir",
            str(support.short_dir("muru-serve-")),
            "--listen",
            f"127.0.0.1:{support.free_port()}",
        ],
        capture_output=True,
        text=True,
        env=without_secrets(),
        timeout=60,
    )
    assert refused.returncode != 0
    assert (
        "secret db_password (DB_PASSWORD) is not bound: set DB_PASSWORD, or bind it in "
        "muru.serve.toml [secrets]" in refused.stdout + refused.stderr
    ), refused

    # The container's variable of the same name is the value under a
    # clean environment, and the file is the one the platform mounted.

    serve = test_serve.start(
        tmp_path,
        "--chdir",
        str(project),
        "--clean-env",
        app=None,
        env={"DB_PASSWORD": "hunter2-value", "MURU_TEST_OUTSIDE": "x"},
    )

    try:
        status, body = serve.get("/")
        assert status == 200, body
        assert json.loads(body) == {"password": "hunter2-value", "key": "k3y-value", "home": None}
        serve.wait_for("secret db_password (DB_PASSWORD): from the environment")
        serve.wait_for(
            f"secret api_key (API_KEY): the file {mounted / 'api-key'} (muru.serve.toml)"
        )
        assert "hunter2-value" not in serve.output() and "k3y-value" not in serve.output()
    finally:
        serve.stop()

    # A variable of serve's binds a name, over the files.

    serve = test_serve.start(
        tmp_path,
        "--chdir",
        str(project),
        app=None,
        env={"MURU_SERVE_SECRET_DB_PASSWORD": "env:SHOP_DB", "SHOP_DB": "from-shop-db"},
    )

    try:
        status, body = serve.get("/")
        assert status == 200, body
        assert json.loads(body)["password"] == "from-shop-db"
        serve.wait_for(
            "secret db_password (DB_PASSWORD): the variable SHOP_DB (MURU_SERVE_SECRET_DB_PASSWORD)"
        )
    finally:
        serve.stop()


def test_a_daemon_binds_each_applications_secrets_to_its_stores(tmp_path: Path) -> None:
    # Two projects name one secret, and each reads its own key.

    daemon = start_daemon(
        tmp_path, config_extra="[secrets.store.local]\nkind = 'file'\nwritable = true\n"
    )
    python = ["--python", sys.executable]
    shop = write_project(tmp_path / "shop")
    blog = write_project(tmp_path / "blog", name="blog")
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

    def seen(host: str) -> dict[str, str]:
        response = daemon.request("/", host=f"{host}.test")
        assert response.status == 200, response.body
        report: dict[str, str] = json.loads(response.body)
        return report

    try:
        for key, value in (
            ("shop.db_password", "shop-pass-value"),
            ("shop.api_key", "shop-key-value"),
            ("blog.db_password", "blog-pass-value"),
            ("prod-key", "prod-key-value"),
            ("flag-pass", "flag-pass-value"),
        ):
            daemon.muructl("secret", "set", "local", key, stdin=value)

        # With no default and no binding, a deploy is refused and says
        # how to bind the name; no release is made.

        refused = daemon.muructl("deploy", *python, cwd=shop, check=False)
        assert refused.returncode != 0
        assert (
            "secret api_key (API_KEY) is not bound: bind it in [app.shop.secrets]" in refused.stderr
        ), refused
        assert daemon.releases("shop") == []

        # The daemon's default keeps each application's secrets apart, and
        # the plan says where each comes from.

        # Issue 1245: the key is a template of typed references, so a
        # mistyped one refuses the file where it once made a key that no
        # store had, and so does a key that does not name the secret.

        config = daemon.base / "muru.toml"
        before = config.read_text()

        for key, why in (
            ("${ap}.${secret:name}", "has ${ap}, which is neither ${app:name} nor ${secret:name}"),
            ("${app}.${name}", "has ${app}, which is not ${app:name}"),
            ("${app:name}", "key needs ${secret:name}, the secret's name"),
            ("${app:name}/${secret:name}", "so a key has no /"),
        ):
            config.write_text(f"{before}\n[secrets.default]\nstore = 'local'\nkey = '{key}'\n")
            refused = daemon.muructl("daemon", "reload", check=False)
            assert refused.returncode != 0, key
            assert why in refused.stdout + refused.stderr, refused

        key = "${app:name}.${secret:name}"
        config.write_text(f"{before}\n[secrets.default]\nstore = 'local'\nkey = '{key}'\n")
        reloaded = daemon.muructl("daemon", "reload").stdout
        assert (
            "changed [secrets.default] (store local, key ${app:name}.${secret:name})" in reloaded
        ), reloaded

        plan = daemon.muructl("deploy", *python, "--dry-run", cwd=shop)
        assert (
            "secret db_password (DB_PASSWORD): local:shop.db_password (the daemon's "
            "[secrets.default])" in plan.stdout
        ), plan
        daemon.muructl("deploy", *python, cwd=shop)

        # Issue 1244: muructl app set records a binding as a binding,
        # which app show and the Admin API give back as one, the next
        # release takes, and app unset removes by the secret's name.

        bound = daemon.muructl("app", "set", "shop", "--secret", "api_key=local:prod-key")
        assert "secrets.api_key = local:prod-key" in bound.stdout, bound
        settings = json.loads(daemon.muructl("app", "show", "shop", "--json").stdout)
        assert settings["secrets"] == {"api_key": {"store": "local", "key": "prod-key"}}, settings
        assert settings["env"] == [], settings
        plan = daemon.muructl("deploy", *python, "--dry-run", cwd=shop)
        assert "secret api_key (API_KEY): local:prod-key ([app.shop.secrets])" in plan.stdout, plan

        # Issue 1228: a listing says which secrets reach each key, and
        # for an application where each of its secrets is kept.

        keys = daemon.muructl("secret", "list", "local").stdout.splitlines()
        assert any(
            line.startswith("shop.db_password: shop's db_password (DB_PASSWORD); set ")
            for line in keys
        ), keys
        assert any(line.startswith("prod-key: shop's api_key (API_KEY); set ") for line in keys)
        assert any(line.startswith("flag-pass: set ") for line in keys), keys
        of_shop = daemon.muructl("secret", "list", "--app", "shop").stdout
        assert "api_key (API_KEY), bound by [app.shop.secrets]: local:prod-key, set " in of_shop
        unbound = daemon.muructl("app", "unset", "shop", "secrets.api_key", "--json")
        assert json.loads(unbound.stdout)["secrets"] == {}, unbound
        assert "secrets." not in daemon.muructl("app", "show", "shop").stdout

        # Issue 1228: a secret is set and removed by the application
        # and the name its project gives it, the daemon finding the key
        # as a deploy would. A bound key with no value refuses the
        # deploy and its dry run, naming the secret, its variables and
        # the key, where it once failed the release at its start.

        removed = daemon.muructl("secret", "remove", "--app", "shop", "api_key")
        assert removed.stdout.strip() == "muru: secret local/shop.api_key removed", removed
        of_shop = daemon.muructl("secret", "list", "--app", "shop").stdout
        assert (
            "api_key (API_KEY), bound by the daemon's [secrets.default]: "
            "local:shop.api_key, not set" in of_shop
        ), of_shop

        for dry in ([], ["--dry-run"]):
            refused = daemon.muructl("deploy", *python, *dry, cwd=shop, check=False)
            assert refused.returncode != 0, refused
            assert (
                "secret api_key (API_KEY) has no value: the key shop.api_key of the store "
                "local is not set" in refused.stdout + refused.stderr
            ), refused

        assert [row["release"] for row in daemon.releases("shop")] == ["shop@r1"]
        named = daemon.muructl("secret", "set", "--app", "shop", "api_key", stdin="shop-key-value")
        assert named.stdout.strip() == "muru: secret local/shop.api_key set", named
        assert (daemon.base / "state" / "secrets" / "local" / "shop.api_key").read_text() == (
            "shop-key-value"
        )
        assert daemon.muructl("deploy", *python, "--dry-run", cwd=shop).returncode == 0

        # A secret set before any release names it is still listed as
        # the application's, by the daemon's default.

        daemon.muructl("secret", "set", "--app", "later", "token", stdin="later-value")
        of_later = daemon.muructl("secret", "list", "--app", "later").stdout
        assert "token (no release names it)" in of_later and "local:later.token" in of_later
        daemon.muructl("secret", "remove", "local", "later.token")

        # The file beside the source binds a name, and an option another.

        (blog / "muru.deploy.toml").write_text(
            "[app.blog.secrets]\napi_key = { store = 'local', key = 'prod-key' }\n\n"
            "[[app.blog.client_class]]\nname = 'office'\naddresses = ['10.0.0.0/8']\n"
        )
        deployed = daemon.muructl(
            "deploy", *python, "--secret", "db_password=local:flag-pass", cwd=blog
        )
        said = deployed.stdout + deployed.stderr
        assert (
            "secret api_key (API_KEY): local:prod-key ([app.blog.secrets] in muru.deploy.toml)"
            in said
        ), deployed
        assert "secret db_password (DB_PASSWORD): local:flag-pass (--secret)" in said, deployed

        # Issue 1244: what the file set of the application's bindings
        # and its own client classes is shown, and a class is removed
        # by its name.

        shown = daemon.muructl("app", "show", "blog").stdout
        assert "secrets.api_key = local:prod-key" in shown, shown
        assert "client_class.office = " in shown, shown
        settings = json.loads(daemon.muructl("app", "show", "blog", "--json").stdout)
        assert [json.loads(text)["name"] for text in settings["client_classes"]] == ["office"]
        removed = daemon.muructl("app", "unset", "blog", "client_class.office").stdout
        assert "client_class." not in removed and "secrets.api_key" in removed, removed
        daemon.muructl("apply", "-f", str(site))

        assert seen("shop") == {
            "password": "shop-pass-value",
            "key": "shop-key-value",
            "home": None,
        }
        assert seen("blog") == {
            "password": "flag-pass-value",
            "key": "prod-key-value",
            "home": None,
        }

        # The release shows each binding, and no command or event a value.

        shown = daemon.muructl("release", "show", "blog@r1").stdout
        assert (
            "secret api_key (API_KEY): local:prod-key ([app.blog.secrets] in muru.deploy.toml)"
            in shown
        ), shown
        everything = (
            said
            + shown
            + plan.stdout
            + daemon.muructl("events").stdout
            + daemon.muructl("deployment", "export", "site").stdout
            + daemon.muructl("app", "show", "blog").stdout
            + daemon.muructl("secret", "list", "local", "--json").stdout
            + daemon.muructl("secret", "list", "--app", "shop", "--json").stdout
            + of_shop
            + of_later
            + refused.stdout
            + refused.stderr
        )

        for value in ("shop-pass-value", "shop-key-value", "flag-pass-value", "prod-key-value"):
            assert value not in everything

        # A project may not name a store, which is the operator's to bind.

        stored = write_project(
            tmp_path / "stored",
            name="stored",
            extra="OTHER = { secret = { store = 'local', key = 'shop.db_password' } }\n",
        )
        refused = daemon.muructl("deploy", *python, cwd=stored, check=False)
        assert refused.returncode != 0
        assert "store" in refused.stderr and "OTHER" in refused.stderr, refused

    finally:
        daemon.stop()
