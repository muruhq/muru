# A background service beside your app

Some work does not belong in a request: sending mail, resizing images,
anything that takes longer than a client should wait. The application
queues it, and a worker of its own runs it. Muru runs that worker as a
service of the project: it starts it beside the application, starts it
again if it exits, keeps its output, and replaces it with each release.

In about fifteen minutes you will write a small application that queues
jobs and a worker that runs them, give the two a database in a named
place and a key to sign the jobs with, run the pair with `muructl run`
and then under the daemon, and deploy new releases to see what the
worker does as each takes over.

This tutorial assumes you have done [deploy with the daemon and roll
back](deploy-and-roll-back.md).

## An application and its worker

```
mkdir jobs && cd jobs
uv init --bare
uv venv
```

The application and the worker share two things. The jobs are rows in a
SQLite database, in a directory the project declares as a [named
place](../howto/places.md), `queue`; Muru tells every process of the
application where it is in `MURU_PLACE_QUEUE`. And the application signs
each job with a key the worker checks, so the worker runs only jobs the
application queued; both read the key from `JOBS_KEY`. Save this as
`tasks.py`, which both import:

```{literalinclude} code/jobs/tasks.py
:language: python
```

The application queues a job for the body of each POST, and lists the
jobs and what became of them for a GET. Save this as `app.py`:

```{literalinclude} code/jobs/app.py
:language: python
```

The worker takes the oldest queued job, runs it, which takes two
seconds, and records the result with the release whose code ran it.
Taking a job is one statement, so two workers never take the same one.
When the worker is asked to stop, with `SIGTERM`, it finishes the job in
hand first. Save this as `worker.py`:

```{literalinclude} code/jobs/worker.py
:language: python
```

## Declare the service, the place and the key

Add these tables to `pyproject.toml`:

```{literalinclude} code/jobs/pyproject.toml
:language: toml
:start-at: "[tool.muru]"
```

`[tool.muru.places]` declares `queue` as a directory in the
application's [data directory](../howto/data-directory.md), which every
release shares, and has Muru make it. `[tool.muru.services.worker]`
declares the worker: `python` as the first word of its command is the
interpreter the application runs on, and `-u` keeps Python from holding
back its output, so each line reaches the log as it is printed.

The key is a secret, and a development run takes no secrets from a
store. `env_file` gives the run the variables of a `.env` file instead.
Save this as `.env`:

```
JOBS_KEY=a-key-for-development
```

## Run the pair

```
muructl run
```

```
muru: using [tool.muru] from ./pyproject.toml
...
muru: serving app:application on http://127.0.0.1:8080 with 1 worker of 4 threads
...
muru: place queue  /Users/you/Library/Application Support/muru/runs/jobs-21c5a713b5e4/data/queue
...
muru: watching /Users/you/jobs for changes to **/*.py
muru: service worker instance 0 started (pid 23623)
muru.service.worker[0]: worker for jobs@r1 is waiting for jobs
muru: service worker instance 0 is ready after 1100ms
```

The run made the place in its own data directory, started the
application, then started the worker beside it. The worker's lines come
through tagged with the service and the instance, `worker[0]`. A
service counts as ready once it has stayed up for a second, unless it
declares a check of its own.

In another terminal, queue two jobs and look at them straight away:

```
curl -d 'hello world' http://127.0.0.1:8080/
curl -d 'a background service' http://127.0.0.1:8080/
curl http://127.0.0.1:8080/
```

```
queued job 1
queued job 2
job 1: queued
job 2: queued
```

A few seconds later the worker has run both:

```
curl http://127.0.0.1:8080/
```

```
job 1: HELLO WORLD (by jobs@r1)
job 2: A BACKGROUND SERVICE (by jobs@r1)
```

The run's terminal has the worker's lines among the requests:

```
19:09:23.773 200 POST / 13B 1.4ms queue=0.0ms app=1.2ms worker=0 id=01M8RADFHXARRSCHXAT49J06C3
19:09:23.781 200 POST / 13B 0.7ms queue=0.0ms app=0.6ms worker=0 id=01M8RADFJ5ARRSCHXAT49J06C4
19:09:23.788 200 GET / 28B 0.5ms queue=0.0ms app=0.4ms worker=0 id=01M8RADFJCARRSCHXAT49J06C5
muru.service.worker[0]: job 1 done: HELLO WORLD
muru.service.worker[0]: job 2 done: A BACKGROUND SERVICE
19:09:28.816 200 GET / 73B 1.7ms queue=0.0ms app=1.4ms worker=0 id=01M8RADMFGARRSCHXAT49J06C6
```

When a change to a `.py` file reloads the run, the worker is started
again with the new release, so it runs the edited code too. Stop the
run with Ctrl-C, which stops the worker with the application:

```
muru.host[23621]: received SIGTERM, stopping
muru.service.worker[0]: worker for jobs@r1 stopped
```

## Under the daemon

The daemon keeps secrets in stores its configuration file declares. Add
a store that keeps each secret in a file, which the daemon may write
when `muructl secret set` asks it to, then start the daemon:

```
muructl daemon config set secrets.store.local.kind file
muructl daemon config set secrets.store.local.writable true
```

```
muru: wrote /Users/you/Library/Application Support/muru/muru.toml
muru: the daemon is not running; it reads the file when it starts
```

```
muructl daemon start
```

```
muru: daemon started (pid 23963), serving on http://127.0.0.1:9080, log /Users/you/Library/Logs/muru/daemon.log
```

If the daemon is already running, from an earlier tutorial, the `set`
has it reload its configuration, and says what changed:

```
muru: reloaded /Users/you/Library/Application Support/muru/muru.toml: changed [secrets.store.NAME] (the stores are local); ...
```

Put a key in the store. `muructl secret set` reads the value from its
standard input, so it never appears on a command line:

```
openssl rand -hex 32 | muructl secret set local jobs-key
```

```
muru: secret local/jobs-key set
```

Give it to the application as `JOBS_KEY`. A setting made with `muructl
app set` holds for every release deployed from then on, and the
application is created if it does not exist yet:

```
muructl app set jobs --secret JOBS_KEY=local:jobs-key
```

```
muru: jobs's settings are changed for the releases deployed from now; no running release changes
env.JOBS_KEY = secret local:jobs-key
```

Deploy. `--wait-services` has the deploy wait until the release's
services are running too:

```
muructl deploy jobs . --wait-services
```

```
muru: release jobs@r1 is ready and serving
muru: jobs is at http://jobs.localhost:9080/
```

```
muructl service list --app jobs
```

```
SERVICE      STATE     UP    PID     SINCE     RESTARTS  COMMAND
jobs/worker  running   1/1   25201   0s        0         /Users/you/jobs/.venv/bin/python -u worker.py
```

A project's service is named with its application, `jobs/worker`. Queue
two jobs again:

```
curl -d 'hello world' http://127.0.0.1:9080/
curl -d 'under the daemon' http://127.0.0.1:9080/
```

and a few seconds later:

```
curl http://127.0.0.1:9080/
```

```
job 1: HELLO WORLD (by jobs@r1)
job 2: UNDER THE DAEMON (by jobs@r1)
```

The numbers start again from 1: the place is in the daemon's data
directory for `jobs` now, not the run's. `muructl release show jobs@r1`
lists the release's places, and says where each came from:

```
  queue    /Users/you/Library/Application Support/muru/data/jobs/queue (the project; as data:queue)
```

The worker's output is in a log of its own, which goes on across
releases:

```
muructl service logs jobs/worker
```

```
2026-12-01T08:09:40.672Z muru.service[0].stdout: worker for jobs@r1 is waiting for jobs
2026-12-01T08:09:42.673Z muru.service[0].stdout: job 1 done: HELLO WORLD
2026-12-01T08:09:44.675Z muru.service[0].stdout: job 2 done: UNDER THE DAEMON
```

The daemon keeps the worker running: one that exits is started again,
after a wait that grows while it keeps exiting soon after each start.
The [services guide](../howto/services.md#when-an-instance-exits) has
the policies.

## A new release takes over the worker

Make the worker say how long each text was. Change `work` in `worker.py`
to this:

```{literalinclude} code/jobs/counted.py
:language: python
:pyobject: work
:emphasize-lines: 3
```

Queue three jobs, wait a second so the worker has taken the first, and
deploy:

```
curl -d 'first job' http://127.0.0.1:9080/
curl -d 'second job' http://127.0.0.1:9080/
curl -d 'third job' http://127.0.0.1:9080/
sleep 1
muructl deploy jobs . --wait-services
```

```
queued job 3
queued job 4
queued job 5
muru: release jobs@r2 is ready and serving
muru: jobs is at http://jobs.localhost:9080/
```

A few seconds later:

```
curl http://127.0.0.1:9080/
```

```
job 1: HELLO WORLD (by jobs@r1)
job 2: UNDER THE DAEMON (by jobs@r1)
job 3: FIRST JOB (by jobs@r1)
job 4: SECOND JOB (10 characters) (by jobs@r2)
job 5: THIRD JOB (9 characters) (by jobs@r2)
```

The worker's log shows the changeover:

```
muructl service logs jobs/worker
```

```
...
2026-12-01T08:09:55.735Z muru.service[0].stdout: job 3 done: FIRST JOB
2026-12-01T08:09:55.735Z muru.service[0].stdout: worker for jobs@r1 stopped
2026-12-01T08:09:56.671Z muru.service[0].stdout: worker for jobs@r2 is waiting for jobs
2026-12-01T08:09:58.677Z muru.service[0].stdout: job 4 done: SECOND JOB (10 characters)
2026-12-01T08:10:00.682Z muru.service[0].stdout: job 5 done: THIRD JOB (9 characters)
```

Once `r2` took the traffic, the daemon sent the old worker `SIGTERM`. It
finished job 3, the one in hand, with the old code, and exited. Only
then did the worker of `r2` start, and it ran the jobs still queued.
That is the default, `switch = "stop-first"`: there are never two
workers, and for the moment between them none is running and the jobs
wait.

## A changeover with no gap

A worker that can run beside a copy of itself can take over with no
gap. Add `switch` to the service's table in `pyproject.toml`:

```toml
[tool.muru.services.worker]
description = "Runs the jobs the application queues"
command = ["python", "-u", "worker.py"]
switch = "start-first"
```

Queue three more jobs and deploy again:

```
curl -d 'fourth job' http://127.0.0.1:9080/
curl -d 'fifth job' http://127.0.0.1:9080/
curl -d 'sixth job' http://127.0.0.1:9080/
sleep 1
muructl deploy jobs . --wait-services
```

```
queued job 6
queued job 7
queued job 8
muru: release jobs@r3 is ready and serving
muru: jobs is at http://jobs.localhost:9080/
```

```
muructl service logs jobs/worker
```

```
...
2026-12-01T08:10:13.659Z muru.service[0].stdout: worker for jobs@r3 is waiting for jobs
2026-12-01T08:10:13.749Z muru.service[0].stdout: job 6 done: FOURTH JOB (10 characters)
2026-12-01T08:10:15.665Z muru.service[0].stdout: job 7 done: FIFTH JOB (9 characters)
2026-12-01T08:10:15.753Z muru.service[0].stdout: job 8 done: SIXTH JOB (9 characters)
2026-12-01T08:10:16.758Z muru.service[0].stdout: worker for jobs@r2 stopped
```

```
curl http://127.0.0.1:9080/
```

```
...
job 6: FOURTH JOB (10 characters) (by jobs@r2)
job 7: FIFTH JOB (9 characters) (by jobs@r3)
job 8: SIXTH JOB (9 characters) (by jobs@r2)
```

The worker of `r3` started while the worker of `r2` was still running,
and the old one was asked to stop once the new one was ready. For two
seconds both took jobs from the queue: `r3` took job 7 while `r2` was
finishing job 6, then `r2` took job 8. No job ran twice, because taking
one is a single statement. The daemon's events tell the same story:

```
muructl events
```

```
    34 19:10:13 info     service.changed      jobs/worker              jobs@r3 takes over; its instances are started, and the old ones stopped once they are ready
    35 19:10:13 info     service.started      jobs/worker              instance 0 started (pid 24667)
    36 19:10:15 info     service.ready        jobs/worker              instance 0 is ready after 1100ms
    37 19:10:17 info     service.stopped      jobs/worker              instance 0 stopped (exited with exit status: 0)
```

Either way a job queued by one release can be run by another release's
code, so the jobs have to make sense to the releases on both sides of a
deploy.

## Clean up

Remove the application, with its releases and its data directory, then
stop the daemon and everything it runs:

```
muructl app remove jobs --data --yes
muructl daemon stop --shutdown
```

The tutorials reach their application at `localhost:9080`, which the
daemon gives to an application only while it is the one serving, so the
next tutorial starts from an empty daemon.
The store and its key stay in the daemon's configuration and state for
the next time.

## From here

- [Services](../howto/services.md) covers every key of a service:
  readiness and liveness checks, restart policies, memory limits,
  several instances, and the services a node runs for no project.

- [Named places](../howto/places.md) covers binding a place to a
  directory of your own on each machine, under `muructl run`, `muructl
  serve` and the daemon.

- [Secrets](../howto/secrets.md) covers the other stores, an
  environment variable or a command such as a vault's, and a secret
  delivered as a file.

- [Containers](../howto/containers.md) runs the same project under
  `muructl serve`, which starts its services beside the application in
  the container.
