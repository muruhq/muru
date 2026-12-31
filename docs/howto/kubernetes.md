# A Kubernetes Deployment

An image built as [in a container](containers.md#an-image) runs in a pod
as it runs under Docker. Its settings come from the environment, so the
whole configuration is in the Deployment.

## The Deployment

```yaml
apiVersion: apps/v1
kind: Deployment
metadata:
  name: shop
spec:
  replicas: 2
  selector:
    matchLabels: {app: shop}
  template:
    metadata:
      labels: {app: shop}
    spec:
      terminationGracePeriodSeconds: 30
      securityContext:
        runAsNonRoot: true
        seccompProfile: {type: RuntimeDefault}
      containers:
        - name: shop
          image: registry.example.com/shop:1.4.2
          env:
            - {name: MURU_SERVE_SHUTDOWN_DELAY, value: "5s"}
            - {name: MURU_SERVE_SHUTDOWN_BUDGET, value: "25s"}
            - {name: MURU_SERVE_TRUSTED_PROXY, value: "private"}
            - {name: MURU_SERVE_LOG_FORMAT, value: "json"}
            - {name: MURU_SERVE_PROCESSES, value: "2"}
            - name: POD_NAME
              valueFrom: {fieldRef: {fieldPath: metadata.name}}
            - name: POD_NAMESPACE
              valueFrom: {fieldRef: {fieldPath: metadata.namespace}}
            - name: NODE_NAME
              valueFrom: {fieldRef: {fieldPath: spec.nodeName}}
          ports:
            - {name: http, containerPort: 8080}
            - {name: admin, containerPort: 9090}
          startupProbe:
            httpGet: {path: /startupz, port: admin}
            periodSeconds: 2
            failureThreshold: 60
          livenessProbe:
            httpGet: {path: /livez, port: admin}
          readinessProbe:
            httpGet: {path: /readyz, port: admin}
            periodSeconds: 2
            failureThreshold: 1
          resources:
            requests: {cpu: "1", memory: 512Mi}
            limits: {cpu: "2", memory: 1Gi}
          resizePolicy:
            - {resourceName: cpu, restartPolicy: NotRequired}
            - {resourceName: memory, restartPolicy: NotRequired}
          securityContext:
            readOnlyRootFilesystem: true
            allowPrivilegeEscalation: false
            capabilities: {drop: ["ALL"]}
          volumeMounts:
            - {name: run, mountPath: /run/muru}
            - {name: tmp, mountPath: /tmp}
      volumes:
        - name: run
          emptyDir: {sizeLimit: 2Gi}
        - name: tmp
          emptyDir: {}
---
apiVersion: v1
kind: Service
metadata:
  name: shop
spec:
  selector: {app: shop}
  ports:
    - {name: http, port: 80, targetPort: http}
```

The pieces, in turn:

- **Two ports.** The application is on `http` and the probes and metrics
  on `admin`. The Service exposes only `http`, so an Ingress in front of
  it never reaches the admin port. A NetworkPolicy can limit the admin
  port to the kubelet and Prometheus.
- **Three probes.** `/startupz` holds the other two off until the
  application has loaded, however long its import takes. `/livez`
  restarts a container whose edge or host has stopped answering, never
  one whose workers are only busy. `/readyz` takes a pod out of the
  Service without restarting it, while no workers are ready or once it is
  stopping. [Probes and metrics](containers.md#probes-and-metrics)
  describes each.
- **Stopping.** SIGTERM fails `/readyz` at once. For
  `MURU_SERVE_SHUTDOWN_DELAY` the pod keeps serving while the Service's
  endpoints and the ingress stop sending to it, closing each connection
  after its response. Then the requests in flight finish and the
  container exits, all within `MURU_SERVE_SHUTDOWN_BUDGET`, which is set
  under `terminationGracePeriodSeconds` and has to cover the delay, the
  requests, the workers' `exit_grace` (2 seconds by default) and a second
  for the edge. A rolling update loses no
  requests and needs no `preStop` hook; [stopping](containers.md#stopping)
  covers the sequence.
- **Restarts in place.** A container restarted in place, by a
  failed liveness probe or anything else, keeps its pod, so its endpoint
  is not marked terminating and leaves the Service only once the
  readiness probe has failed `failureThreshold` times. Keep
  `MURU_SERVE_SHUTDOWN_DELAY` longer than `periodSeconds` times
  `failureThreshold` of the readiness probe, here 5 seconds against 2.
  Muru answers `/readyz` itself rather than through a worker, so a
  `failureThreshold` of 1 does not take a busy pod out of the Service.
- **The proxy in front.** The ingress controller's connections come from
  pod addresses, so `MURU_SERVE_TRUSTED_PROXY=private` applies its
  `Forwarded` and `X-Forwarded-*` headers. Name its range instead to
  trust nothing else; [behind a proxy](behind-a-proxy.md) has the
  details.
- **The security context.** The pod passes the `restricted` Pod Security
  Standard: a user ID other than root, any ID the platform assigns, no
  privilege escalation, no capabilities, and a read-only root filesystem.
  Only `/run/muru` and `/tmp` are written, so they are the only volumes.
  Request bodies too large to hold in memory are spooled to `/run/muru`,
  up to `--spool-quota` (1 GB by default), so its `sizeLimit` is above
  that. A volume with `medium: Memory` would count those bodies against
  the container's memory limit. `runAsNonRoot` needs the image's `USER`
  to be a number, as in the [image](containers.md#an-image).
- **Resources.** `MURU_SERVE_PROCESSES` sets two workers, one for each
  CPU of the limit; nothing is worked out from the limits. With the
  memory limit, the memory guard replaces the largest worker when the
  container runs short, before the kernel kills one, and the start lines
  warn when two workers that each come to copy what the host holds would
  not fit. [Container limits](containers.md#container-limits) shows where
  the memory goes and the lines that report it. The `resizePolicy` lets
  the limits change without a restart; [resizing](#resizing) says what
  that changes. Requests that wait for a worker take memory in the edge, so
  at most 500 wait unless `MURU_SERVE_MAX_QUEUED_REQUESTS` says otherwise, as
  [where the memory goes](containers.md#where-the-memory-goes) describes.
  More are answered 503 with `Retry-After`, and the pod goes on answering the
  others.
- **Logs.** With `MURU_SERVE_LOG_FORMAT=json` every line on standard
  output is one JSON record, a traceback included, carrying the pod, its
  namespace and its node from the Downward API variables, which is what a
  collector such as Fluent Bit or Vector reads from the node.
  [Logs](containers.md#logs) shows the records.

## Resizing

Kubernetes can change a running container's CPU and memory in place,
through `kubectl patch --subresource resize` or a VerticalPodAutoscaler
in its `InPlaceOrRecreate` mode. With `restartPolicy: NotRequired` for
both, the container keeps running, and `muructl serve` reads its limits
when it uses them, so a resize applies at the next memory check:

- **More memory** gives the workers more room at once, and the memory
  guard works from the new limit.
- **Less memory** is safe while the workers fit under it. Kubernetes
  holds a decrease below what the container uses until its use drops.
- **More or fewer CPUs** change the time the same workers get.

muructl logs each change, with the old and the new value, and gives its
start warnings again against the new limits, so a decrease that leaves
the workers too little room says so. `muructl status` in the pod shows
the limits as they are now.

The worker count and a worker's `hard_limit` are configuration, not
limits, so a resize does not change them. Changing either is a change to
the Deployment, which rolls out new pods.

A VerticalPodAutoscaler in its `Recreate` mode evicts the pod and
creates another with the new resources. A HorizontalPodAutoscaler on
`muru_capacity_utilization`, below, and a VerticalPodAutoscaler on CPU
and memory can run together, since they act on different figures.

## Autoscaling

A HorizontalPodAutoscaler scales on `muru_capacity_utilization`, how full
the workers are, averaged over 30 seconds, rather than on CPU, which stays
low while an application waits on its database with every slot busy. For
an ASGI application the metric also counts the CPU its workers use, so the
same rule serves a WSGI and an ASGI application. Prometheus scrapes the
admin port:

```yaml
template:
  metadata:
    annotations:
      prometheus.io/scrape: "true"
      prometheus.io/port: "9090"
```

The Prometheus adapter makes the metric a pods metric:

```yaml
rules:
  - seriesQuery: 'muru_capacity_utilization{namespace!="",pod!=""}'
    resources:
      overrides:
        namespace: {resource: namespace}
        pod: {resource: pod}
    metricsQuery: 'avg(<<.Series>>{<<.LabelMatchers>>}) by (<<.GroupBy>>)'
```

and the autoscaler keeps it near 70 percent:

```yaml
apiVersion: autoscaling/v2
kind: HorizontalPodAutoscaler
metadata:
  name: shop
spec:
  scaleTargetRef: {apiVersion: apps/v1, kind: Deployment, name: shop}
  minReplicas: 2
  maxReplicas: 10
  metrics:
    - type: Pods
      pods:
        metric: {name: muru_capacity_utilization}
        target: {type: AverageValue, averageValue: 700m}
```

KEDA can scale on the same figure, or on how long requests wait, with a
Prometheus trigger. This one takes the longer of the wait at the edge for a
slot and the wait for a worker's event loop, which is where an ASGI
application's requests wait:

```yaml
apiVersion: keda.sh/v1alpha1
kind: ScaledObject
metadata:
  name: shop
spec:
  scaleTargetRef: {name: shop}
  minReplicaCount: 2
  maxReplicaCount: 10
  triggers:
    - type: prometheus
      metadata:
        serverAddress: http://prometheus.monitoring:9090
        query: >-
          max(histogram_quantile(0.95, sum by (le, phase)
          (rate(muru_request_phase_seconds_bucket{app="shop",phase=~"queue|loop"}[2m]))))
        threshold: "0.1"
```

[Saturation for an autoscaler](metrics.md#saturation-for-an-autoscaler)
describes these figures.

## Keeping data

Files the application keeps between images go on volumes, named as its
[data directory](data-directory.md) and its parts. A SQLite database
needs a block-backed ReadWriteOnce claim, since its locks and WAL mode
need a local file system, so a Deployment with a database on it runs
one replica, with the `Recreate` strategy so the old pod lets go of the
claim before the new one mounts it. Media the replicas share can be a
ReadWriteMany claim of its own:

```yaml
spec:
  replicas: 1
  strategy: {type: Recreate}
  template:
    spec:
      securityContext:
        fsGroup: 10001
      containers:
        - name: shop
          env:
            - {name: MURU_SERVE_DATA_DIR, value: /data}
            - {name: MURU_SERVE_MEDIA_DIR, value: /media}
          volumeMounts:
            - {name: data, mountPath: /data}
            - {name: media, mountPath: /media}
      volumes:
        - name: data
          persistentVolumeClaim: {claimName: shop-data}
        - name: media
          persistentVolumeClaim: {claimName: shop-media}
```

`fsGroup` gives the volumes to the pod's group, so its user can write
them. A Job that runs a migration mounts the same claims and sets the
same variables, or mounts the same [serve
file](containers.md#the-serve-file), and
`muructl command run` in an image `muructl build --deployment` made
takes the data directory they name as `muructl serve` does. With a database server in place of SQLite, the data directory is
only for files, and the replicas can share it on a ReadWriteMany claim.

## Migrations

Declare the migration as a [command](commands.md) of the project:

```toml
[tool.muru.commands.migrate]
description = "Apply database migrations"
run = ["python", "manage.py", "migrate", "--noinput"]
timeout = "30m"
```

A Job runs it from the new image, before the Deployment is updated to
it:

```yaml
apiVersion: batch/v1
kind: Job
metadata:
  name: shop-migrate-1-4-2
spec:
  backoffLimit: 0
  template:
    spec:
      restartPolicy: Never
      securityContext:
        runAsNonRoot: true
        seccompProfile: {type: RuntimeDefault}
      containers:
        - name: migrate
          image: registry.example.com/shop:1.4.2
          command: ["muructl", "command", "run", "migrate"]
          securityContext:
            allowPrivilegeEscalation: false
            capabilities: {drop: ["ALL"]}
```

With no application named and nothing serving in the Job's pod,
`muructl` runs the command itself, with the image's interpreter, the
project's `[tool.muru.env]` variables and the command's timeout, and
exits with its status, so a failed migration fails the Job. Give the Job
the environment variables, secrets, serve file and volumes the
Deployment's containers have: in an image `muructl build --deployment`
made, the migration takes the places `muructl serve` would, so it reads
the same settings and uses the same [data directory](#keeping-data).
An image built some other way sets `MURU_COMMAND_AS=serve` for the
same ([the places of a
command](commands.md#the-places-of-a-command-muructl-runs-itself)).
`parallelism` is 1 by default, which keeps the migration to one run. An init container or a
Helm pre-upgrade hook runs the same command.

`muructl exec -- alembic upgrade head` runs a command that is not
declared, the same way.

## Scheduled commands

`muructl serve` runs no [schedules](commands.md#schedules), since a pod
cannot know how many replicas of it there are. A CronJob runs the
command instead, from the same image:

```yaml
apiVersion: batch/v1
kind: CronJob
metadata:
  name: shop-clearsessions
spec:
  schedule: "30 3 * * *"
  timeZone: Australia/Sydney
  concurrencyPolicy: Forbid
  jobTemplate:
    spec:
      backoffLimit: 0
      template:
        spec:
          restartPolicy: Never
          securityContext:
            runAsNonRoot: true
            seccompProfile: {type: RuntimeDefault}
          containers:
            - name: clearsessions
              image: registry.example.com/shop:1.4.2
              command: ["muructl", "command", "run", "clearsessions"]
              securityContext:
                allowPrivilegeEscalation: false
                capabilities: {drop: ["ALL"]}
```

`concurrencyPolicy: Forbid` skips a run due while one is under way, as
the daemon does. As for a migration's Job, give the CronJob the
environment variables and secrets the Deployment's containers have.

## A background worker

A background worker, such as Celery, RQ or Dramatiq, runs as a
Deployment of its own from the application's image. Declare it as a
[command](commands.md) of the project, with no `timeout`, so that it
runs until it is stopped:

```toml
[tool.muru.commands.worker]
description = "Process background tasks"
run = ["celery", "-A", "shop", "worker", "--loglevel", "info"]
stop_timeout = "25s"
```

The Deployment runs the command as its container's command:

```yaml
apiVersion: apps/v1
kind: Deployment
metadata:
  name: shop-worker
spec:
  replicas: 3
  selector:
    matchLabels: {app: shop-worker}
  template:
    metadata:
      labels: {app: shop-worker}
    spec:
      terminationGracePeriodSeconds: 30
      securityContext:
        runAsNonRoot: true
        seccompProfile: {type: RuntimeDefault}
      containers:
        - name: worker
          image: registry.example.com/shop:1.4.2
          command: ["muructl", "command", "run", "worker"]
          livenessProbe:
            exec:
              command:
                - sh
                - -c
                - muructl exec -- celery -A shop inspect ping --destination celery@$HOSTNAME
            periodSeconds: 60
            timeoutSeconds: 20
          securityContext:
            allowPrivilegeEscalation: false
            capabilities: {drop: ["ALL"]}
```

The pieces, in turn:

- **The command.** With no application named and nothing serving in the
  pod, `muructl` runs the command itself, with the image's interpreter
  and the project's `[tool.muru.env]` variables, as it runs a
  [migration](#migrations), for as long as the command runs. A worker
  that exits ends the container with its status, and Kubernetes starts
  it again.

- **The same settings as the web side.** Give the worker the environment
  variables, secrets, serve file and volumes the web Deployment's
  containers have: it reads the same settings, reaches the same broker
  and database and uses the same [data directory](#keeping-data). The shutdown delay and budget of `muructl
  serve` do not apply to it; its stop is the command's own, below.

- **Probes.** The worker takes no requests, so it has no readiness or
  startup probe, and nothing in `muructl` answers on a port in its pod.
  A liveness probe, if it has one, is the worker's own check as an exec
  probe. `muructl exec` runs the check with the worker's interpreter and
  environment, here Celery's `inspect ping` of this pod's worker, which
  Celery names after the pod's host name.

- **Stopping.** On SIGTERM, `muructl` sends SIGTERM to the worker's own
  process, which stops its pool itself: Celery's warm shutdown lets the
  tasks under way finish. What is left once the command's
  `stop_timeout` has passed is killed, after 10 seconds when the command
  sets none. Set it inside `terminationGracePeriodSeconds`, here 25
  seconds of 30, since the kubelet's SIGKILL at the end of the pod's
  grace ends `muructl` and the worker together. [Stopping a
  command](commands.md#stopping-a-command) has the details.

- **Scaling.** `replicas` sets how many workers run, apart from the web
  Deployment's: `kubectl scale deployment/shop-worker --replicas 5`
  changes it without touching the web side.

## Looking inside a pod

`muructl` in the container reaches `muructl serve` through its run
directory, so `kubectl exec` runs the commands that read or adjust a
running application:

```
kubectl exec deploy/shop -- muructl status
kubectl exec deploy/shop -- muructl logs --access --follow
kubectl exec deploy/shop -- muructl debug stacks
kubectl exec deploy/shop -- muructl restart --all
kubectl exec deploy/shop -- muructl command run backup
```

Whoever may exec into the pod may use them, which RBAC decides.

The debugging commands work in the pod above as it is, with every
capability dropped, no privilege escalation and the `RuntimeDefault`
seccomp profile, and need no `SYS_PTRACE` or other change to its
security context. `muructl debug stacks` and `muructl debug profile`
reach the host, which reads its own workers: on Python 3.15 and later it
reads them from outside, as their parent and the same user, which the
kernel allows a process to do to its descendants; on earlier versions
it asks each worker, which needs nothing at all. In a namespace that
enforces the `restricted` Pod Security Standard nothing has to be
added.
