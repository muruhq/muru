# Flask and Django

Nothing in either framework needs to know about Muru. Point `muructl run`
at the WSGI callable the framework already gives you.

Both frameworks are part of Muru's own test suite. The examples use
development mode; under the [daemon](daemon.md) the same entrypoint is
deployed.

## Flask

```
muructl run app:app
```

where `app.py` holds `app = Flask(__name__)`. With the application factory
pattern, name the factory and add `--factory`:

```
muructl run app:create_app --factory
```

The factory is called in each worker after the fork, so a database pool or
cache client it creates belongs to that worker. Without `--factory`, the
factory itself would be served and fail on every request, so Muru refuses
to start, since a callable taking no required arguments cannot be an
application. The `factory` key of the `[tool.muru]` table applies to the
table's own entrypoint only; an entrypoint named on the command line needs
`--factory`. Flask's own development server is not involved; `flask run`
and `muructl run` are alternatives.

Flask catches an exception a view raises, logs it through its logger,
which goes to standard error and so appears in the terminal tagged with
the worker, and answers with its own plain 500 page. Muru sees an
ordinary response, so the access log line has no `reason=`. To have
Muru's [error page](error-pages.md) instead, with the traceback in
development mode and `reason=app_error` in the access log, let the
exception reach Muru:

```python
app.config["PROPAGATE_EXCEPTIONS"] = True
```

## Django

```
DJANGO_SETTINGS_MODULE=mysite.settings muructl run mysite.wsgi:application
```

`mysite/wsgi.py` is the file `startproject` generated, which already
calls `get_wsgi_application()`. Setting `DJANGO_SETTINGS_MODULE` in the
environment is the usual way; the generated `wsgi.py` also sets a default
with `os.environ.setdefault`, so often nothing is needed.

Django imports its settings and builds the URL resolver when the
application is first called, not at import time, so preloading is clean.
If a settings module opens a database connection at import time, the
[import check](../how-it-works/preload.md) says so and the workers import
the application themselves instead.

The view modules are imported the first time a URL resolves to them, so
each worker loads them on its first request to the page. The toolbar's
Timing panel shows them as "importing modules", and listing them in
[`preload_modules`](../how-it-works/preload.md#modules-loaded-on-first-use)
has the host import them before the fork:

```toml
[tool.muru]
entrypoint = "mysite.wsgi:application"
preload_modules = ["mysite.urls", "shop.views"]
```

Importing `mysite.urls` imports the views it names. The listed modules
are imported after the entrypoint, whose `get_wsgi_application()` has
set Django up by then, so a view module may import models.

Django also answers an unhandled exception itself, with its debug page
when `DEBUG = True` and its `handler500` view otherwise. Setting
`DEBUG_PROPAGATE_EXCEPTIONS = True` lets the exception reach Muru, which
answers with its own error page and records `reason=app_error`.

Static files: Django serves them only under `runserver`, so under Muru a
request for one reaches the application and finds no URL. The edge can
serve them instead, from the directory `collectstatic` fills, which is
a directory of each release's own that Muru gives as `MURU_STATIC_DIR`
(see the [static files guide](static-files.md#built-files)):

```python
STATIC_ROOT = os.environ.get("MURU_STATIC_DIR", BASE_DIR / "staticfiles")
```

```toml
[[tool.muru.static]]
path = '/static/'
dir = 'static:'
cache = { max_age = '1y', immutable = true }

[tool.muru.commands.collectstatic]
run = ['python', 'manage.py', 'collectstatic', '--noinput']
before_fork = true
timeout = '5m'
```

Under the daemon the `collectstatic` command runs once for each release,
before its workers fork, so each release serves its own assets. A
release deployed as
[a snapshot](local-development.md#deploying-a-snapshot) builds them
this way, since its copy of the source is read-only and holds no built
files. In
development, add Django's static file patterns to the URLs, which serve
them while `DEBUG = True` from each application's own `static`
directory, with no `collectstatic`, and add nothing otherwise:

```python
from django.contrib.staticfiles.urls import staticfiles_urlpatterns

urlpatterns += staticfiles_urlpatterns()
```

Under `muructl run` the `static:` entry's directory is empty until
`muructl command run collectstatic` fills it, and its requests reach
Django's patterns meanwhile. In an image for `muructl serve`, run
`python manage.py collectstatic --noinput` when the image is built,
which fills `staticfiles` in the project. The
[Django tutorial](../tutorials/first-django-site.md) does all three.

The database, `MEDIA_ROOT` and other files kept from one release to the
next go in the application's data directory; [keeping data between
releases](data-directory.md#django) has the settings.

Flask serves its package's `static` folder itself under any server.
Declaring it in the project hands those requests to the edge instead,
with the same `url_for('static', ...)` paths:

```toml
[[tool.muru.static]]
path = '/static/'
dir = 'source:shop/static'
```

`source:` names a directory in the project; a plain relative path,
`dir = 'shop/static'`, means the same. A Django project that serves an
application's own `static` directory beside the `static:` entry above
writes it `source:shop/static`, so the two are not confused.

Flask's instance folder, where its tutorial keeps the database, goes in
the application's data directory with `Flask(__name__,
instance_path=os.environ.get("MURU_DATA_DIR"))`; [keeping data between
releases](data-directory.md#flask) has the rest.

## Both

- Put the settings in `[tool.muru]` of pyproject.toml and run with no
  arguments:

  ```toml
  [tool.muru]
  entrypoint = "mysite.wsgi:application"
  threads = 8
  ```

- The run reloads on changes to any `.py` file under the project; the
  first request after a change waits for the new workers rather than
  failing. `--reload-include '**/*.html'` adds templates to what is
  watched, and `--reload-exclude` takes files out of it; an exclude wins,
  so `--reload-exclude '**/*.py'` watches the included patterns alone.
  Virtualenvs, `__pycache__`, `.git`, editor files and what `.gitignore`
  names are never watched, and the start-up line says what is.
  `--no-reload` turns reloading off for a run, and the patterns can live
  in the project's run table with the port, HTTPS and the access log;
  [settings for muructl run](run-settings.md) has the table.
- `--https` gives the browser a TLS connection, which is needed to test
  `SESSION_COOKIE_SECURE`, `CSRF_COOKIE_SECURE` and `SECURE_SSL_REDIRECT`
  in Django, or `SESSION_COOKIE_SECURE` in Flask. Do not turn on HSTS in
  development: Muru warns if the application sends the header, because the
  browser would apply it to every server on localhost.
- Request bodies up to 10 MB are accepted unless the project asks for
  another [`max_body_size`](timeouts.md#what-the-application-asks); the framework's
  own limits (`DATA_UPLOAD_MAX_MEMORY_SIZE`, `MAX_CONTENT_LENGTH`) still
  apply inside the application.
