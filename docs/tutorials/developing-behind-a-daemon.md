# Develop behind your local daemon

A detour serves your working copy of an application through a daemon on
your own machine, as a release of that application. Requests reach it
through the daemon's edge, its port, host names and routes, while the
code runs in a development run in your terminal, with reload on change,
the toolbar and tracebacks. Only the browsers you choose see the
detour; every other request goes to the release you deployed.

In about fifteen minutes you will turn detours on, deploy an
application, open a detour to a copy of it, change the copy and see the
change through the daemon, read a traceback, and close the detour.

This tutorial assumes you have done [Deploy with the daemon and roll
back](deploy-and-roll-back.md). It runs the daemon as your own user, as
that one does.

## A project with a release

As in the deploy tutorial, a release is a source directory, here `v1`,
sharing the project's virtualenv:

```
mkdir welcome && cd welcome
uv init --bare
uv venv
mkdir v1
```

Save this as `v1/app.py`:

```{literalinclude} code/detour/v1/app.py
:language: python
```

The page says which release served it, from `muru.context()`, so you
can tell the deployed release from the detour.

Save this as `v1/pyproject.toml`:

```{literalinclude} code/detour/v1/pyproject.toml
:language: toml
```

`app` names the application the directory is a release of, which a
command given the directory, or run from it, takes when you name none.

## Turn detours on

Detours are off until the daemon's configuration turns them on, and the
daemon reads the setting when it starts. Set it, then start the daemon:

```
muructl daemon config set daemon.detours true
```

```
muru: wrote /Users/you/Library/Application Support/muru/muru.toml
muru: the daemon is not running; it reads the file when it starts
```

```
muructl daemon start
```

```
muru: daemon started (pid 94392), serving on http://127.0.0.1:9080, log /Users/you/Library/Logs/muru/daemon.log
```

If the daemon is already running, add `--restart` to the `daemon
config set` command, which restarts it with the new setting while its
releases keep serving.

## Deploy the release

`muructl deploy` takes the directory, and deploys it as the application
its `pyproject.toml` names:

```
muructl deploy v1
```

```
muru: release welcome@r1 is ready and serving
muru: welcome is at http://welcome.localhost:9080/
```

```
curl http://127.0.0.1:9080/
```

```
<!doctype html>
<html>
<head><title>Welcome</title></head>
<body>
<h1>Welcome</h1>
<p>Served by welcome@r1</p>
</body>
</html>
```

## Open a detour

Your working copy is a checkout of the application. Here it is a copy of
the release, beside it in the project directory:

```
cp -R v1 work
```

Open a detour of `welcome` from the checkout, with the toolbar on, and
have it open a browser in preview of the detour. `--chdir` names the
checkout, so you stay in the project directory. The checkout's
`pyproject.toml` names the application with `app`, so the command needs
no name:

```
muructl detour run --chdir work --toolbar --open-preview
```

```
muru: using [tool.muru] from work/pyproject.toml
...
muru: serving app:application on detour welcome@dev-8224 of the daemon at /tmp/muru-501/admin.sock with 1 worker of 4 threads
...
muru: traffic: previews only; muructl preview gives an entry link
muru: development mode: error pages show tracebacks, no releases are kept, the run reloads on change, and the daemon's edge serves the clients and compresses; Ctrl-C ends the detour
muru: toolbar on: the edge inserts it into HTML pages, with each request's record under /_muru/toolbar/
muru: dashboard on http://127.0.0.1:56653/
...
muru: muructl commands run from /Users/you/welcome/work or /Users/you/welcome reach this run
muru: opened http://localhost:9080/ in preview of welcome@dev-8224
muru: watching /Users/you/welcome/work for changes to **/*.py
```

The daemon opened the detour as a release of `welcome` with the ID
`dev-8224`, and the run serves it on a socket of its own, with no port.
It takes previews only: the browser it opened followed a one-time entry
link, which gave it a preview cookie and sent it on to
`http://localhost:9080/`. That browser shows:

```
Welcome

Served by welcome@dev-8224
```

with the toolbar's badge in the bottom right corner, which says
`detour: preview`. Every other client still gets the release you
deployed. In another terminal, in `welcome`:

```
curl http://127.0.0.1:9080/
```

```
<!doctype html>
<html>
<head><title>Welcome</title></head>
<body>
<h1>Welcome</h1>
<p>Served by welcome@r1</p>
</body>
</html>
```

`muructl preview --header` gives the header that previews the detour
without a cookie, for curl or a test client. In `welcome` it previews
the application the project's `pyproject.toml` names, which means its
open detour:

```
muructl preview --header
```

```
Muru-Preview: dev-8224.fbb069e474d91c6193fb99cb96a28d61
```

```
curl -H "$(muructl preview --header)" http://127.0.0.1:9080/
```

```
<!doctype html>
<html>
<head><title>Welcome</title></head>
<body>
<h1>Welcome</h1>
<p>Served by welcome@dev-8224</p>
<script src="/_muru/toolbar/toolbar.js" data-request="01M8RG5HQGV30TM3SY50809Y0R" data-dashboard="http://127.0.0.1:56653/request/01M8RG5HQGV30TM3SY50809Y0R" data-detour="preview" async></script></body>
</html>
```

The `<script>` element is the toolbar, which the daemon's edge adds to
the pages of a detour that is previewed. `muructl detour list` shows the
detour:

```
muructl detour list
```

```
APP      RELEASE   LABEL  PID    TRAFFIC  SINCE  DIRECTORY
welcome  dev-8224  -      78951  preview  13s    /Users/you/welcome/work
```

## Change the code

Change `work/app.py` so that it greets whoever the query string names:

```{literalinclude} code/detour/named.py
:language: python
:emphasize-lines: 1-2,19-21
```

When you save the file the run reloads, and its terminal says so:

```
muru: reloading, /Users/you/welcome/work/app.py changed
muru.host[79571]: preloaded app:application in 2 ms
muru.host[79571]: app:application is served as WSGI
muru.host[79571]: worker 0 started as pid 79572
muru.host[79571]: worker 0 (pid 79572) is ready
muru: switched to release r2
muru.host[78955]: received SIGTERM, stopping
```

The run counts its own releases, `r2` here; to the daemon and to the
application it is still the detour `dev-8224`. Open
http://localhost:9080/?name=Ada in the browser that is in preview:

```
Welcome, Ada

Served by welcome@dev-8224
```

The change went through the daemon's edge, on the address the deployed
release serves, and nothing was deployed.

## A traceback

Open http://localhost:9080/ again, with no name. The new code reads
`name` from the query string without checking it is there, so the
request fails. The browser shows the run's error page, with the toolbar
on it:

```
500 Internal Server Error

The application raised an exception.

Reason      app_error
Request id  01M8RG698CV30TM3SY50809Y0S

Traceback (most recent call last):
  File "/Users/you/welcome/work/app.py", line 20, in application
    greeting = f"Welcome, {escape(query['name'][0])}"
                                  ~~~~~^^^^^^^^
KeyError: 'name'
```

A detour's error pages are the run's, so the traceback reaches the
browser through the daemon. The run's terminal has it too, with the
request's line:

```
muru.worker[0]: ERROR muru: the application raised an exception
muru.worker[0]: Traceback (most recent call last):
muru.worker[0]:   File "/Users/you/welcome/work/app.py", line 20, in application
muru.worker[0]:     greeting = f"Welcome, {escape(query['name'][0])}"
muru.worker[0]:                                   ~~~~~^^^^^^^^
muru.worker[0]: KeyError: 'name'
20:50:19.404 500 GET / 1506B 11ms queue=0.0ms app=11ms reason=app_error worker=0 id=01M8RG698CV30TM3SY50809Y0S
```

Fix it with a name to fall back on:

```{literalinclude} code/detour/fixed.py
:language: python
:pyobject: application
:emphasize-lines: 4-5
```

The run reloads, as `r3`, and the page says `Welcome, visitor`, served
by `welcome@dev-8224`.

## Close the detour

Press Ctrl-C in the run's terminal:

```
muru.host[79793]: received SIGTERM, stopping
```

The run ended, and the daemon closed the detour and removed its release
with it. Every request goes back to the deployed release at once,
including the browser that was in preview: reload it and it shows
`Served by welcome@r1`. Its preview cookie now reaches nothing, and that
response removes it. The daemon's events record the detour:

```
muructl events
```

```
     8 20:49:41 info     detour.opened        welcome@dev-8224         detour welcome@dev-8224 opened by the development run with pid 78951 in /Users/you/welcome/work, taking preview
     9 20:50:31 info     detour.closed        welcome@dev-8224         detour welcome@dev-8224 of the development run with pid 78951 in /Users/you/welcome/work closed: its run went away
```

The change is still only in `work`. Deploying it is a release like any
other:

```
muructl deploy work
```

```
muru: release welcome@r2 is ready and serving
muru: welcome is at http://welcome.localhost:9080/
```

## Clean up

Remove the application, with its releases and its data directory, then
stop the daemon and everything it runs:

```
muructl app remove welcome --data --yes
muructl daemon stop --shutdown
```

The tutorials reach their application at `localhost:9080`, which the
daemon gives to an application only while it is the one serving, so the
next tutorial starts from an empty daemon.
Detours stay on in the daemon's configuration for the next time.

## From here

- [Developing locally with Muru](../howto/local-development.md) puts
  `muructl run`, a deploy to your daemon and a detour side by side, with
  the names, ports and certificates they use and the files each reads.

- [Develop behind a local daemon with a detour](../howto/detours.md)
  covers detours in full: sending a share of the real traffic to one,
  taking only some paths, several detours of one application and what
  the daemon leaves to the run.

- [Your first canary](first-canary.md) deploys a release to a share of
  the traffic first and lets the daemon decide whether to promote it.

- [Debugging a page](debugging-a-page.md) goes further with the toolbar
  and the request records a development run keeps.
