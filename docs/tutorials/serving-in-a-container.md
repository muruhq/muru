# Serve your app in a container

`muructl run` is for development, and the daemon serves applications on
a server. In a container, `muructl serve` is the container's main
process: it serves one application, with its health checks on a port of
their own, and stops cleanly when the container is stopped.

In about fifteen minutes you will build an image of a small application,
run it with Docker, look at its logs and its health check, stop it and
see a request in flight finish, run the same image under Docker Compose,
and roll out a new version of it.

This tutorial needs Docker, with Compose, and uv. It assumes you have
done [the first tutorial](first-wsgi-app.md). [How Muru
works](../how-it-works/index.md#three-ways-to-run-the-same-parts)
describes `muructl serve` beside `muructl run` and the daemon.

## A small project

Make a directory for the project, in a directory of its own so it does
not meet the `hello` of [Run your first WSGI app](first-wsgi-app.md):

```
mkdir -p container/hello && cd container/hello
```

Save this as `app.py`:

```{literalinclude} code/container/v1/app.py
:language: python
```

It answers with the name of the machine it runs on, which in a container
is the container's ID, so you can tell one container from the next. A
request for `/slow` takes three seconds, which you will use when you
stop the container.

Save this as `pyproject.toml`:

```{literalinclude} code/container/v1/pyproject.toml
:language: toml
```

The `[tool.muru]` table tells Muru what to serve, and `[project] name`
names the application. The image installs the project's dependencies
from a lock file, so make one, even though this project has none:

```
uv lock
```

## The image

Save this as `Dockerfile`:

```{literalinclude} code/container/v1/Dockerfile
:language: dockerfile
```

The first stage installs `muructl` from PyPI and builds the project's
environment in `/app/.venv`: the dependencies first, from `uv.lock`, so
that layer is reused until they change, then the project itself, with
the runtime library unpacked into `/opt/muru`. The second stage copies
`muructl`, the environment and the runtime library onto a clean base,
runs as a user of its own, and gives `muructl serve` the directory
`/run/muru` to write in. The health check asks `muructl probe ready`,
and `muructl serve` with no argument finds the application from the
`[tool.muru]` table in the working directory.

Save this as `.dockerignore`, which keeps what does not belong in the
image out of the copy of the project:

```{literalinclude} code/container/v1/.dockerignore
:language: text
```

Build the image:

```
docker build -t hello .
```

Among Docker's lines are `muructl build`'s own. The last step's say what
it ran and what it built:

```
muru: building /app/.venv with uv sync --frozen --no-dev --no-build --compile-bytecode
muru: Bytecode compiled 0 files in 67ms
muru: built /app/.venv on Python 3.13.18 (cp313)
```

followed by a line saying it fetched the runtime library from PyPI and
one saying it recorded the build in `/app/.venv/muru.build.toml`, where
`muructl serve` finds the runtime library. Nothing is installed when the container starts: everything it runs is in
the image.

## Run it

```
docker run -d --name hello -p 8080:8080 hello
curl http://127.0.0.1:8080/
```

```
Hello from 3f59a265fbc2
```

The application is served on port 8080, and the container's ID is the
start of the long ID `docker run` printed. Everything `muructl serve`
writes goes to standard output, so `docker logs` has it:

```
docker logs hello
```

```
muru: container limits: no CPU quota, 10 CPUs from cpuset.cpus.effective, no memory.max
muru: using [tool.muru] from ./pyproject.toml
muru: runtime library 1.0.0 from /opt/muru (from the build record /app/.venv/muru.build.toml)
muru: admin port on http://0.0.0.0:9090/
muru.host[20]: preloaded app:application in 1 ms
muru.host[20]: app:application is served as WSGI
muru.host[20]: worker 0 started as pid 23
muru.host[20]: worker 0 (pid 23) is ready
muru: serving app:application on http://0.0.0.0:8080 with 1 worker of 4 threads
muru: data     none; --data-dir or MURU_SERVE_DATA_DIR names one, normally a volume
muru: static   /app/staticfiles (not there)
muru: admin socket /run/muru/admin.sock
2026-12-01T07:24:38.870Z 200 GET / 24B 2.2ms queue=0.0ms app=1.7ms worker=0 id=01M8R7VHJPF7K6HVDMRN8Q30Y2
muru: the host holds 43MB once the application is imported
```

The first line is what the container may use, read from its cgroup.
Then the same parts start as under `muructl run`: the host imports the
application and forks a worker, and the edge serves on port 8080. The
admin port, 9090, answers the probes and serves the metrics. This
project keeps no data and has no static files, so it has no data
directory and its static directory is not there. The line with the
request's time is the access log; the other lines have none, since
Docker records a time for each line itself (`docker logs -t` shows it).
The last says how much memory the host holds once it has imported the
application.

## Its health check

Once the worker is ready, the health check passes, and `docker ps` says
so:

```
docker ps --filter name=hello
```

```
CONTAINER ID   IMAGE     COMMAND           CREATED         STATUS                   PORTS                                         NAMES
3f59a265fbc2   hello     "muructl serve"   11 seconds ago   Up 10 seconds (healthy)   0.0.0.0:8080->8080/tcp, [::]:8080->8080/tcp   hello
```

The check runs `muructl probe ready` inside the container, which asks
`muructl serve` whether its workers are ready and exits 0 when they are.
You can run it yourself, and the other commands that read a running
application work through `docker exec` too:

```
docker exec hello muructl probe ready
```

```
ok
```

```
docker exec hello muructl status
```

```
run      pid 7 version 1.0.0
app      hello@r1
project  /app
serving  http://0.0.0.0:8080
socket   /run/muru/admin.sock
run dir  /run/muru/release
websockets 0 open
queue    at most 500 requests may wait for a worker
cpu      no CPU quota, 10 CPUs from cpuset.cpus.effective
memory   no memory.max
caps     max_body_size 100MB (built-in), queue_timeout 30s (built-in), request_deadline 10m (built-in), body_idle_timeout 5m (built-in), response_idle_timeout 5m (built-in), websocket_max_message_size 64MB (built-in)
disk     /run/muru (run, spool) 55.1GB free of 58.4GB
data     none: muructl serve was given no data directory; --data-dir or MURU_SERVE_DATA_DIR names one
```

The application is named `hello`, from `[project] name`, and the release
is always `r1`: a container serves one version, and a new version is a
new image.

## Stop it

Start a slow request in the background, and stop the container while it
runs:

```
curl http://127.0.0.1:8080/slow &
docker stop hello
```

The request finishes, and its answer arrives before `docker stop`
returns:

```
Hello from 3f59a265fbc2
hello
```

`docker stop` sends SIGTERM. The readiness check fails at once, the
listener closes, the request in flight finishes and the workers stop.
The end of the log says so:

```
docker logs hello
```

```
muru: stopping: readiness now fails; draining for up to 8s
muru: stopped accepting connections; 2 still open, draining
2026-12-01T07:24:54.632Z 200 GET /slow 24B 3.00s queue=0.1ms app=3.00s worker=0 id=01M8R7W0Z7F7K6HVDMRN8Q30Y2
muru.host[20]: received SIGTERM, stopping
```

and the container exited cleanly:

```
docker inspect -f '{{.State.ExitCode}}' hello
```

```
0
```

All of it fits in 8 seconds unless set otherwise, inside the 10 that
`docker stop` gives before it kills the container.

## Under Compose

Remove the stopped container, so its name and port are free:

```
docker rm hello
```

Save this as `compose.yaml`:

```{literalinclude} code/container/v1/compose.yaml
:language: yaml
```

The service runs the image you built, and builds it when asked. Its
environment sets one of `muructl serve`'s settings: every setting has a
`MURU_SERVE_` variable, and this one runs two workers. The container's
root filesystem is read-only, as it can be in production, so
`/run/muru`, where `muructl serve` writes, and `/tmp` are memory-backed
mounts, the first given to the image's user; [In a
container](../howto/containers.md#files-it-writes) says what it writes
there.

```
docker compose up -d
docker compose ps
```

```
NAME            IMAGE     COMMAND           SERVICE   CREATED         STATUS                   PORTS
hello-hello-1   hello     "muructl serve"   hello     7 seconds ago   Up 7 seconds (healthy)   0.0.0.0:8080->8080/tcp, [::]:8080->8080/tcp
```

Request the page twice and look at the log:

```
curl http://127.0.0.1:8080/
curl http://127.0.0.1:8080/
docker compose logs
```

```
hello-1  | muru.host[20]: worker 0 started as pid 23
hello-1  | muru.host[20]: worker 1 started as pid 24
hello-1  | muru.host[20]: worker 0 (pid 23) is ready
hello-1  | muru.host[20]: worker 1 (pid 24) is ready
hello-1  | muru: serving app:application on http://0.0.0.0:8080 with 2 workers of 4 threads
...
hello-1  | 2026-12-01T07:25:10.866Z 200 GET / 24B 2.3ms queue=0.1ms app=1.7ms worker=0 id=01M8R7WGTH8SBECGKETM6VX8NB
hello-1  | 2026-12-01T07:25:10.881Z 200 GET / 24B 1.8ms queue=0.0ms app=1.4ms worker=1 id=01M8R7WGV08SBECGKETM6VX8NC
```

Two workers, each serving one of the requests.

## A new version

Change the greeting in `app.py`:

```{literalinclude} code/container/v2/app.py
:language: python
:emphasize-lines: 4
```

To watch the change, keep requests going in another terminal:

```
while true; do curl -s http://127.0.0.1:8080/; sleep 0.1; done
```

Then build the new image and replace the container with one of it:

```
docker compose up -d --build
```

```
 Image hello Building
...
 Image hello Built
 Container hello-hello-1 Recreate
 Container hello-hello-1 Recreated
 Container hello-hello-1 Starting
 Container hello-hello-1 Started
```

The build reuses the layers that hold `muructl` and the dependencies,
and rebuilds from the copy of the project on. Compose stops the old
container, which finishes the requests it has, and starts the new one,
so the loop's lines change from `Hello from 60e44bc4513d` to
`Hello again from febe129bc93d`, a new container. A request in the
moment between the two fails, since no container is serving then, and
prints nothing. A Kubernetes Deployment starts the new container before
stopping the old one, as [a Kubernetes
Deployment](../howto/kubernetes.md) describes.

## Clean up

Stop the loop with Ctrl-C, then remove the Compose project and the
image:

```
docker compose down
docker rmi hello
```

## From here

- [In a container](../howto/containers.md) covers the image in full: the
  build steps, every setting and its variable, the container's memory
  and CPU limits, logs as JSON, a read-only root filesystem, data on a
  volume and the stop sequence.

- [A Kubernetes Deployment](../howto/kubernetes.md) runs the image in a
  pod, with its probes, rolling updates and sizing.

- [Commands and migrations](commands-and-migrations.md) declares the
  project's commands, which run in the container with `docker exec` or
  in a container of their own.
