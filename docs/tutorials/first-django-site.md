# Your first Django site

Django runs on Muru unchanged: the `wsgi.py` and `asgi.py` that
`startproject` writes are all Muru needs. What changes is everything
`manage.py runserver` used to do for you, static files above all.

In about twenty minutes you will make a Django project, serve it in
development with `muructl run`, get its admin styled and log in, serve
the same project over ASGI, and then deploy it to the daemon with
production settings, the edge serving the static files itself.

This tutorial assumes you have done [the first
tutorial](first-wsgi-app.md) and [deploy with the daemon and roll
back](deploy-and-roll-back.md).

## A project

```
mkdir mysite && cd mysite
uv init --bare
uv add django
uv run django-admin startproject mysite .
uv run manage.py migrate
uv run manage.py createsuperuser
```

`createsuperuser` asks for a name, an email address and a password; you
will log in with them.

Tell Muru where the WSGI application is, so that neither `muructl run`
nor a deploy needs to be told each time. Add this to `pyproject.toml`:

```toml
[tool.muru]
entrypoint = "mysite.wsgi:application"
```

## Run it

```
muructl run
```

With no arguments, `muructl run` reads the `[tool.muru]` table and uses
the project's `.venv`. Open http://127.0.0.1:8080/ and Django's welcome
page appears. Then open http://127.0.0.1:8080/admin/. The login page is
there, but unstyled, and the terminal says why:

```
muru.worker[0]: Not Found: /static/admin/css/base.css
```

`runserver` serves static files itself when `DEBUG` is on. No other
server does that for Django, Muru included: under `muructl run`, a
request for `/static/` reaches Django like any other and finds no URL
for it. In development, Django's own answer is to add its static file
patterns to the URLs. Change `mysite/urls.py` to this:

```{literalinclude} code/mysite/urls.py
:language: python
:emphasize-lines: 2,9
```

The run sees the change, starts a new release and switches to it.
Reload the page and the admin is styled. Django's welcome page at `/`
gives way to its 404 page, as it does once a project has URLs of its
own. `staticfiles_urlpatterns()`
adds nothing when `DEBUG` is off, so it does no harm in production,
where something else serves the files, as you will see below.

Log in with the user you made. Sessions, the CSRF check on the login
form and the database all work as they do under `runserver`, because
Django is doing them; Muru only carries the requests.

Stop the server with Ctrl-C.

## The same site over ASGI

`startproject` also wrote `mysite/asgi.py`. Serve that instead:

```
muructl run mysite.asgi:application
```

```
muru.host[4242]: mysite.asgi:application is served as ASGI
```

The site is the same, admin and all. Under ASGI each worker runs an event
loop, Django's async views run on it, and its ordinary views run on the
worker's thread pool. Use whichever your project needs; the rest of this
tutorial uses WSGI. Stop it with Ctrl-C.

## Production settings

In production, `DEBUG` is off, the secret key comes from outside the
code, and static files are collected into one directory. Save this as
`mysite/production.py`:

```{literalinclude} code/mysite/production.py
:language: python
```

It takes everything from the development settings and changes what
production needs. `STATIC_ROOT` is where `collectstatic` copies every
application's static files, the admin's among them. Muru gives each
release a directory of its own for them, as `MURU_STATIC_DIR`, so a
release never overwrites the files of another that is still serving;
the fallback is for `collectstatic` run outside Muru.

With `DEBUG` off, Django serves nothing from that directory, so have
the edge serve it, and have each release fill it before it serves. Add
this to `pyproject.toml`, below the entrypoint:

```toml
[[tool.muru.static]]
path = "/static/"
dir = "static:"
cache = { max_age = "1h" }

[tool.muru.commands.collectstatic]
description = "Collect the static files"
run = ["python", "manage.py", "collectstatic", "--noinput"]
before_fork = true
timeout = "5m"
```

`static:` names the release's own static directory. A request under
`/static/` is answered from it when a file is there and reaches Django
otherwise. `before_fork = true` makes `collectstatic` a gate: under the
daemon it runs once for each release, with the release's settings,
after the release has imported Django and before its workers start, so
a release never serves a page without its assets. Under `muructl run`
the directory stays empty and `staticfiles_urlpatterns()` serves the
files, as before.

## Deploy it

Start the daemon if it is not running, give the application its
production settings, which belong to this deployment rather than the
code, and deploy the project:

```
muructl daemon start
muructl app set mysite --env DJANGO_SETTINGS_MODULE=mysite.production --env DJANGO_SECRET_KEY=change-me
muructl deploy mysite .
```

`muructl app set` keeps the variables on the application, so this
release and every later one gets them, without giving them again on each
deploy. In production the secret key would be a secret, `--secret
DJANGO_SECRET_KEY=STORE:KEY`, so only its reference is stored.

```
muru: release mysite@r1 is ready and serving
muru: mysite is at http://mysite.localhost:9080/
```

The entrypoint, the static entry and the gate came from `[tool.muru]`
and the interpreter from the project's `.venv`. Before the release
served, the gate ran `collectstatic` into its static directory:

```
muructl command runs mysite
```

```
RUN    COMMAND       RELEASE  TRIGGER              STARTED              STATE
1      collectstatic r1       gate:before_fork     2026-11-02T10:11:09Z exited with status 0 after 412ms
```
 The admin is at
http://127.0.0.1:9080/admin/ again, styled, and the access log shows the
difference between the two kinds of request:

```
muructl logs --access
```

```
2026-11-02T10:11:13.430Z 200 GET /static/admin/css/base.css 24kB 0.0ms release=mysite@r1 host=127.0.0.1 reason=static id=01M60ZW3WNC5HY2QHF3EFRTZQS
2026-11-02T10:11:13.436Z 200 GET /admin/login/ 4294B 21ms release=mysite@r1 host=127.0.0.1 queue=0.0ms app=21ms worker=0 id=01M60ZW3WWC5HY2QHF3EFRTZQS
```

The stylesheet was served by the edge from the release's own static
directory, with caching headers and an `ETag`, compressed for a client
that accepts it, without reaching a worker. The login page came from the
release.

## Migrations

The daemon does not run `manage.py migrate`. Run it yourself, with the
production settings, before deploying a release that needs it:
`muructl exec -- python manage.py migrate` runs it for the project in
the current directory, and [database migrations](../howto/migrations.md)
covers running it with a release. While a
deploy switches from one release to the next, both serve for a moment
against the same database, so a migration should leave the schema usable
by the release before it as well: add a column in one release, start
using it in the next, and remove the old one after that.

The database here is `db.sqlite3` beside the code, which the daemon
reads from the project directory you deployed. A project deployed from
a new directory each time, as a checkout per release is, keeps its
database in the application's data directory, which every release
shares; [keeping data between releases](../howto/data-directory.md#django)
has the settings.

## Clean up

Remove the application, with its releases and its data directory, then
stop the daemon and everything it runs:

```
muructl app remove mysite --data --yes
muructl daemon stop --shutdown
```

The tutorials reach their application at `localhost:9080`, which the
daemon gives to an application only while it is the one serving, so the
next tutorial starts from an empty daemon.

## From here

- [Flask and Django](../howto/flask-and-django.md) has more on running
  Django, error pages and HTTPS in development.

- [Static files](../howto/static-files.md) covers cache headers,
  precompressed files and fallbacks to the application.

- [Secrets](../howto/secrets.md) delivers the secret key from a store
  rather than the command line.

- [Your first canary](first-canary.md) works for a Django release just
  as it does for the small application there.
