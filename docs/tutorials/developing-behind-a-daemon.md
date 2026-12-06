# Develop behind your local daemon

A daemon on your own machine holds the work you have finished. Each
piece is deployed to it as a snapshot: a copy of the project as it was,
which the release runs from, so the release stays the same while you go
on editing. A detour then serves your working directory through the
same daemon, as a release of the application. Requests reach it through
the daemon's edge, its port, host names and routes, while the code runs
in a development run in your terminal, with reload on change, the
toolbar and tracebacks. Only the browsers you choose see the detour;
every other request goes to the release you deployed.

In about fifteen minutes you will turn detours on, deploy an
application as a snapshot, open a detour of its directory, change the
code and see the change through the daemon while the deployed release
stays as it was, read a traceback, close the detour, deploy the change,
and roll back to the first release's code.

This tutorial assumes you have done [Deploy with the daemon and roll
back](deploy-and-roll-back.md), and that you have uv, which Muru uses
to build environments. It runs the daemon as your own user, as that
tutorial does.

## A project with a lock

```
mkdir welcome && cd welcome
uv init --bare
```

Save this as `app.py`:

```{literalinclude} code/detour/app.py
:language: python
```

The page says which release served it, from `muru.context()`, so you
can tell the deployed release from the detour.

Add this table to `pyproject.toml`:

```{literalinclude} code/detour/pyproject.toml
:language: toml
:start-at: "[tool.muru]"
```

The application takes the project's name, `welcome`. Lock the project,
which has no dependencies but needs a lock for the daemon to build the
release's environment from:

```
uv lock
```

Save this as `muru.deploy.toml`, beside `pyproject.toml`:

```{literalinclude} code/detour/muru.deploy.toml
:language: toml
```

`muructl deploy` reads the file, and `snapshot = true` has it deploy a
copy of the project's files in place of the directory itself.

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

## Deploy a snapshot

`muructl deploy` with no arguments deploys the project in the current
directory:

```
muructl deploy
```

```
muru: snapshot of /Users/you/welcome: 4 file(s), 1.2KB, sha256:5d0c1f7a9b3e2c4d6f8a0b1c3d5e7f9a1b2c4d6e8f0a1b3c5d7e9f0a2b4c6d8e, stored
muru: release welcome@r1 is ready and serving
muru: welcome is at http://welcome.localhost:9080/
```

muructl packed the project's four files, the daemon stored them in its
state directory and built an environment from `uv.lock`, and the
release runs from that copy.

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

The release runs from its copy, so the project directory is yours to
work in. Open a detour of `welcome` from it, with the toolbar on, and
have it open a browser in preview of the detour:

```
muructl detour run --toolbar --open-preview
```

```
muru: using [tool.muru] from pyproject.toml
...
muru: serving app:application on detour welcome@dev-8224 of the daemon at /tmp/muru-501/admin.sock with 1 worker of 4 threads
...
muru: traffic: previews only; muructl preview gives an entry link
muru: development mode: error pages show tracebacks, no releases are kept, the run reloads on change, and the daemon's edge serves the clients and compresses; Ctrl-C ends the detour
muru: toolbar on: the edge inserts it into HTML pages, with each request's record under /_muru/toolbar/
muru: dashboard on http://127.0.0.1:56653/
...
muru: muructl commands run from /Users/you/welcome reach this run
muru: opened http://localhost:9080/ in preview of welcome@dev-8224
muru: watching /Users/you/welcome for changes to **/*.py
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
the project's application, which means its open detour:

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
welcome  dev-8224  -      78951  preview  13s    /Users/you/welcome
```

## Change the code

Change `app.py` so that it greets whoever the query string names:

```{literalinclude} code/detour/named.py
:language: python
:emphasize-lines: 1-2,19-21
```

When you save the file the run reloads, and its terminal says so:

```
muru: reloading, /Users/you/welcome/app.py changed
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
release serves, and nothing was deployed. The deployed release still
runs the code it was deployed with, although `app.py` has changed. In
the other terminal:

```
curl 'http://127.0.0.1:9080/?name=Ada'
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
  File "/Users/you/welcome/app.py", line 20, in application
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
muru.worker[0]:   File "/Users/you/welcome/app.py", line 20, in application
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
     8 20:49:41 info     detour.opened        welcome@dev-8224         detour welcome@dev-8224 opened by the development run with pid 78951 in /Users/you/welcome, taking preview
     9 20:50:31 info     detour.closed        welcome@dev-8224         detour welcome@dev-8224 of the development run with pid 78951 in /Users/you/welcome closed: its run went away
```

## Deploy the change

The change is in your directory and not in the release. Deploy it:

```
muructl deploy
```

```
muru: snapshot of /Users/you/welcome: 4 file(s), 1.4KB, sha256:a41e7c0b9d2f3a5c6e8f0a1b2d4c6e8f0a2b4c6d8e0f1a3b5c7d9e1f3a5b7c9d, stored
muru: release welcome@r2 is ready and serving
muru: welcome is at http://welcome.localhost:9080/
```

```
curl 'http://127.0.0.1:9080/?name=Ada'
```

```
<!doctype html>
<html>
<head><title>Welcome</title></head>
<body>
<h1>Welcome, Ada</h1>
<p>Served by welcome@r2</p>
</body>
</html>
```

Each release has its own copy of the code. `muructl release list` shows
them by the start of each copy's digest:

```
muructl release list welcome
```

```
RELEASE                  STATE      SERVING  WORKERS          COMMIT             DISK SOURCE
welcome@r2               ready      yes      1 (1x4)          -                 5.0MB stored sha256:a41e7c0b9d2f
welcome@r1               retained            1 (1x4)          -                 5.0MB stored sha256:5d0c1f7a9b3e
                         warm until 21:01 UTC; a rollback to it is instant
```

## Roll back to the first release's code

```
muructl rollback welcome
```

```
curl 'http://127.0.0.1:9080/?name=Ada'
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

The first release is serving again, with the code it was deployed
with: the page greets nobody by name. `app.py` in your directory still
holds the change.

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

- [Developing locally with Muru](../howto/local-development.md) says
  what `muructl run`, a detour and a snapshot deployed to your daemon
  are each for, with the names, ports and certificates they use and the
  files each reads.

- [Develop behind a local daemon with a detour](../howto/detours.md)
  covers detours in full: sending a share of the real traffic to one,
  taking only some paths, several detours of one application and what
  the daemon leaves to the run.

- [Your first canary](first-canary.md) deploys a release to a share of
  the traffic first and lets the daemon decide whether to promote it.

- [Debugging a page](debugging-a-page.md) goes further with the toolbar
  and the request records a development run keeps.
