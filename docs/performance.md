# Performance

Python web servers are often chosen from a chart of requests per second.
This page says what such a chart measures and what it leaves out, what
Muru costs a request and when that cost matters, and how to measure a
server with your own application.

It applies to any server you are weighing, Muru among them.

## What a hello-world benchmark measures

The usual benchmark serves a handler that returns a few bytes, and
drives it as hard as the load generator can. The figure it reports is
the most requests a second the server completed.

With a handler that does nothing, the application's share of each
request is close to zero, so the figure is the server's own cost per
request and little else: reading the request, calling the application
and writing the response. It is a peak, taken with every worker busy
all the time and requests waiting in a queue.

That is a real property of a server, and it is one property:

- **It is the cost with no application.** A request that queries a
  database, renders a template or calls another service spends
  milliseconds doing so, against a server cost counted in tens of
  microseconds.

- **It is throughput at saturation, not response time.** A site runs
  well below its capacity, where what its users see is how long a
  request takes, and how long the slowest take.

- **It often measures the load generator too.** When the generator runs
  on the same machine it takes CPU from the server, and a fast server is
  held back by a slow generator.

## What Muru costs a request

A request to Muru goes through two processes. The edge accepts the
connection, reads the request and chooses a worker, and sends the
request to it over a Unix socket. The worker calls the application and
sends the response back the same way.
[The worker protocol](how-it-works/worker-protocol.md#what-the-hop-costs)
describes the hop.

A server whose worker processes accept connections themselves has one
process on that path where Muru has two. The second process is what the
edge's features rest on: one queue shared by every worker, releases
that run side by side and take traffic without a restart, workers that
are recycled and replaced while clients stay connected, and static
files and TLS served without Python.

The cost shows in three places:

- **The time around the application.** Routing at the edge, the
  crossing to the worker, building the environ or scope and the
  crossing back take several hundredths of a millisecond for each
  request.

- **Waking two processes.** At a low request rate both the edge and the
  worker have gone to sleep between requests, and each takes time to
  wake. A request to an idle server therefore takes longer than one to
  a busy server, by a few tenths of a millisecond.

- **CPU for each request.** Two processes handle each request, so Muru
  uses more CPU for a request with no application than one process
  does. At saturation on a hello-world handler that is lower peak
  throughput, by a wide margin against the fastest servers.

Measured on Linux with a handler that returns 14 bytes, three ways:
one client connection sending each request as the last is answered
("back to back"), 300 requests a second over 8 connections, where every
request finds the processes asleep ("idle"), and 64 connections sending
without pause ("peak").

| 14 byte response | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| Mean response time, back to back | 0.13 ms | 0.10 ms | 0.07 ms | 0.16 ms | 0.05 ms | 0.08 ms |
| Mean response time, idle | 0.54 ms | 0.47 ms | 0.31 ms | 1.01 ms | 0.38 ms | 0.53 ms |
| Requests a second, peak | 59,300 | 23,900 | 246,000 | 55,400 | 277,100 | 223,800 |
| CPU time for a request, back to back | 0.10 ms | 0.09 ms | 0.04 ms | 0.15 ms | 0.03 ms | 0.05 ms |
| CPU time for a request, peak | 0.07 ms | 0.16 ms | 0.02 ms | 0.09 ms | 0.01 ms | 0.02 ms |
| Muru's own phases, back to back | 0.06 ms | | | 0.06 ms | | |
| Muru's own phases, idle | 0.25 ms | | | 0.32 ms | | |

How each server was run:

| Server | Configuration |
| --- | --- |
| Muru WSGI | the daemon, 4 worker processes of 4 threads |
| Muru ASGI | the daemon, 4 worker processes, one event loop each |
| gunicorn | 4 worker processes of the `gthread` class, 4 threads each |
| Granian WSGI | 4 worker processes, `--blocking-threads 4` |
| uvicorn | 4 worker processes, with uvloop and httptools |
| Granian ASGI | 4 worker processes |

What the table says of Muru:

- **Back to back,** a request takes 0.03 to 0.11 ms longer than on the
  other servers, of which 0.06 ms is Muru's own phases.

- **Idle,** it takes 0.1 to 0.6 ms longer, with 0.25 to 0.32 ms in
  Muru's own phases: the edge and the worker each being woken, twice.

- **At peak,** Muru answers 55,000 to 59,000 requests a second where
  Granian and uvicorn answer 220,000 to 280,000. Muru spends 0.07 to
  0.09 ms of CPU on a request that does nothing, and they spend 0.01 to
  0.02 ms.

[Where the figures come from](#where-the-figures-come-from) gives the
versions, the machine and the limits of the method.

Muru reports this cost for every request it serves. The `edge`,
`transit`, `prepare` and `return` phases of
[`muru_request_phase_seconds`](howto/metrics.md#where-a-requests-time-goes)
are Muru's own time, apart from the waits and from the application.

### Measure Muru as it is deployed

`muructl run` is the development command, and costs more for each
request than the two ways Muru runs an application in production:
`muructl serve` in a container and the daemon on a machine. Those two
measured alike, and `muructl run` did not, even with its access log,
reloading, toolbar, tracing and import report turned off:

| 14 byte response | WSGI, `run` | WSGI, `serve` | WSGI, daemon | ASGI, `run` | ASGI, `serve` | ASGI, daemon |
| --- | --- | --- | --- | --- | --- | --- |
| Mean response time, back to back | 0.14 ms | 0.13 ms | 0.13 ms | 0.17 ms | 0.16 ms | 0.16 ms |
| Mean response time, idle | 0.62 ms | 0.56 ms | 0.54 ms | 1.29 ms | 1.02 ms | 1.01 ms |
| Requests a second, peak | 39,500 | 63,200 | 59,300 | 34,200 | 56,600 | 55,400 |
| CPU time for a request, peak | 0.12 ms | 0.07 ms | 0.07 ms | 0.15 ms | 0.09 ms | 0.09 ms |
| Muru's own time, empty handler at half of capacity | 0.24 ms | 0.17 ms | 0.18 ms | 0.32 ms | 0.25 ms | 0.25 ms |

With a handler that takes a millisecond or more, and in the
measurements of uneven costs and of blocking handlers below, the three
measured alike. Benchmark Muru under `muructl serve` or the daemon,
configured as it will be deployed: a figure from `muructl run` is the
development command's.

## When that cost matters

A fixed cost matters in proportion to what it is added to. Added to a
handler that returns at once it is a quarter of the request. Added to a
handler that takes a millisecond it is about 6%, to one that takes 5 ms
about 1%, and to one that takes 20 ms under half of one percent.

```{image} images/performance/muru-share.svg
:alt: Muru's own time as a percentage of the response time, by the handler's CPU time, for WSGI and ASGI at 50 percent of capacity
:width: 80%
```

The handler burns 0, 1, 5 or 20 ms of Python, from 4 worker processes
(of 4 threads each for WSGI), at half of what that handler's capacity
was measured to be. Muru's own time is its `edge`, `connect`,
`transit`, `prepare` and `return` phases, as a share of the mean
response time the client saw.

| Handler CPU | Muru's own time, WSGI | Share of the response, WSGI | Muru's own time, ASGI | Share of the response, ASGI |
| --- | --- | --- | --- | --- |
| 0 ms | 0.18 ms | 24% | 0.25 ms | 28% |
| 1 ms | 0.08 ms | 6.5% | 0.08 ms | 6.4% |
| 5 ms | 0.07 ms | 1.2% | 0.07 ms | 1.2% |
| 20 ms | 0.12 ms | 0.5% | 0.08 ms | 0.3% |

Muru's own time is larger for the handler that does nothing because
half of that handler's capacity is 30,000 requests a second for WSGI
and 25,000 for ASGI, which keeps the edge busy. Nearer capacity the
shares stay of the same order and vary more from one measurement to the
next.

The cost dominates in two kinds of workload:

- **Very high rates of near-empty requests.** A service that answers
  tens of thousands of requests a second, each with almost no work,
  spends most of its CPU in the server. The peak figures above are that
  case.

- **Response time budgets in tens of microseconds.** Where the whole
  budget for a request is under a tenth of a millisecond, a second
  process on the path is most of it.

For those, a server whose worker processes accept connections
themselves does less work for each request, and suits better.

At that scale the server is one cost among several. A Python handler
that does real work, such as parsing a request, querying a cache and
building a response, takes tens of microseconds itself before it has
waited on anything. Where a request's whole budget is that small, the
programming language the handler is written in matters as much as the
server in front of it, and the choice of server is best made together
with that one.

## What a throughput figure does not show

Most of what decides how a server behaves in production is outside a
hello-world test. Each of these is worth measuring, or at least asking
about, for any server.

### Response time at the load you run

A site is sized to run at a half to three quarters of its capacity, so
that a burst has somewhere to go. Measure there, at a fixed request
rate, and read the 95th and 99th percentiles of the response time as
well as the median. Two servers with the same peak throughput can have
quite different tails at 70% of it.

### Requests of uneven cost

Real traffic mixes fast requests with slow ones. What happens to a fast
request that arrives while the slow ones are running depends on where
requests wait.

Muru's edge holds one queue for all the workers of a group, and gives a
request to whichever worker has a place free first. When each worker
process accepts connections itself, a connection is with one process
from the moment it is accepted, and its requests wait there even while
another process is free.

```{image} images/performance/uneven-p90.svg
:alt: 90th percentile response time with 2 requests in 100 slow, for Muru, gunicorn and Granian serving WSGI and Muru, uvicorn and Granian serving ASGI, at 50 and 75 percent load
:width: 100%
```

The measurement was made twice. In the first every request burns 1 ms
of Python. In the second, 2 requests in 100, drawn at random, burn 50
ms more. The servers are configured as in the table above, each with 4
worker processes, and the servers of an interface are given the same
request rate over 256 connections: a half and three quarters of the
lowest capacity among them, which was Muru's for both interfaces.

With every request costing the same, the servers are alike: medians
within 0.2 ms of each other, and every 99th percentile under 4 ms:

| Response time, even costs | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| Median, 50% load | 1.0 ms | 1.0 ms | 0.9 ms | 1.0 ms | 0.8 ms | 0.9 ms |
| 90th percentile, 50% load | 1.2 ms | 1.9 ms | 1.7 ms | 1.2 ms | 1.6 ms | 1.6 ms |
| 99th percentile, 50% load | 1.4 ms | 2.9 ms | 2.5 ms | 1.4 ms | 2.4 ms | 2.3 ms |
| Median, 75% load | 1.1 ms | 1.1 ms | 1.0 ms | 1.0 ms | 0.9 ms | 1.0 ms |
| 90th percentile, 75% load | 1.3 ms | 2.0 ms | 1.8 ms | 1.3 ms | 1.7 ms | 1.7 ms |
| 99th percentile, 75% load | 3.0 ms | 3.8 ms | 2.8 ms | 2.3 ms | 2.6 ms | 2.5 ms |

With 2 requests in 100 slow, which is what the chart shows, the 99th
percentile is the slow requests themselves, so the median and the 90th
percentile are the ones that say what happened to the fast requests:

| Response time, 2 in 100 slow | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| Median, 50% load | 1.1 ms | 1.0 ms | 0.9 ms | 1.0 ms | 1.1 ms | 1.1 ms |
| 90th percentile, 50% load | 1.3 ms | 42 ms | 6.5 ms | 1.4 ms | 87 ms | 48 ms |
| 99th percentile, 50% load | 61 ms | 129 ms | 65 ms | 58 ms | 189 ms | 101 ms |
| Median, 75% load | 1.2 ms | 6.2 ms | 1.1 ms | 1.1 ms | 1.9 ms | 3.0 ms |
| 90th percentile, 75% load | 6.4 ms | 76 ms | 12 ms | 10 ms | 99 ms | 75 ms |
| 99th percentile, 75% load | 72 ms | 190 ms | 100 ms | 72 ms | 169 ms | 160 ms |

What the measurement shows:

- **At half load a fast request on Muru was seldom held up by a slow
  one.** Its 90th percentile stayed under 1.5 ms, where the other
  servers' was 6.5 to 87 ms.

- **At three quarters the figures vary from run to run.** Muru's 90th
  percentile was 6 to 10 ms, Granian WSGI's 12 ms and the others' 75 to
  99 ms. Muru ASGI's was 10 ms under the daemon and 53 to 56 ms under
  `muructl run` and `muructl serve`, measured the same way in the same
  session: an ASGI request is given to a worker's event loop at once,
  on every server, and waits behind whatever that loop is running.

- **With even costs the shared queue changes little.** Every server's
  slowest requests were within a few milliseconds.

Each figure is the median of three runs of 15 seconds.

### Overload

Past its capacity a server has to do something with the requests it
cannot serve. Look for whether they queue without limit, whether a
request that has waited too long is answered or left to hang, and
whether the server recovers as soon as the load falls.

Muru answers a request 503 when it has waited for a worker longer than
its [queue timeout](howto/timeouts.md), and counts those answers in the
[metrics](howto/metrics.md).

### Slow clients and large bodies

A benchmark's clients are on the same machine or the same network, and
read a response as fast as it is written. Real clients are slow, and a
worker that waits for one is a worker not serving another. Look for
what holds a worker while a request body arrives or a response drains.

Muru's edge reads the request head before a worker is involved, and
holds what it can of a response for the client.
[The client's part](howto/metrics.md#the-clients-part) says how each
is measured.

### Deploying

A server is restarted for every release of the application. Run the
benchmark through a deploy and count the requests that failed or took
seconds.

In Muru a new release starts beside the running one and takes traffic
when it is ready, and the old one finishes the requests it has.
[Releases and traffic](how-it-works/releases-and-traffic.md) describes
it.

### Crashes, memory and recycling

Workers crash, and grow in memory over days. Look for what happens to
the requests in a worker that dies, how a worker that has grown is
replaced, and whether capacity dips while it is.

The guides to [memory](howto/memory.md) and
[recycling](howto/recycling.md) say what Muru does.

### Seeing where the time went

When a request is slow, the first question is whether it waited or
worked, and where. Look for what the server reports for each request
besides its total time.

Muru times each request through its phases, in the
[metrics](howto/metrics.md#where-a-requests-time-goes), the
[access log](howto/logging.md) and the
[toolbar](howto/toolbar.md), and gives each worker group a
[diagnosis](howto/scaling.md#watching-and-overriding) of what holds it
back.

## Behind a proxy

gunicorn's documentation strongly recommends running it behind a
proxy, and names nginx. uvicorn's recommends nginx in front of it for
resilience, over a Unix socket. Any server can also end up behind one: a load balancer, a Kubernetes ingress, or an nginx that
serves several sites on one machine. A proxy reads each request and
sends it on, so it adds its own cost to every request, and it changes
how requests reach the server's worker processes.

The figures above have nothing in front of any server. These have nginx
in front of every server, Muru's edge included, arranged four ways:

| Arrangement | How nginx reaches the server |
| --- | --- |
| Unix socket, keepalive | over a Unix socket, keeping up to 64 connections open between requests (`keepalive 64`, with `proxy_http_version 1.1` and an empty `Connection` header) |
| Unix socket, connection per request | over a Unix socket, with a new connection for each request: nginx's default, and what the nginx examples in gunicorn's and uvicorn's documentation do |
| TCP, keepalive | over loopback TCP, keeping connections open as above |
| TCP, connection per request | over loopback TCP, with a new connection for each request |

nginx 1.24 ran 6 worker processes on the servers' CPUs, and its CPU is
counted with the server's. gunicorn listened with `--bind unix:PATH`,
uvicorn and Granian with `--uds PATH`, and Muru's daemon on a
[Unix socket listener](howto/behind-a-proxy.md#a-proxy-on-a-unix-socket).

### Hello world behind nginx

```{image} images/performance/proxy-peak.svg
:alt: Peak requests a second for a 14 byte response, for each server with no proxy and behind nginx in four arrangements
:width: 100%
```

| Requests a second, peak | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| No proxy | 59,300 | 23,900 | 246,000 | 55,400 | 277,100 | 223,800 |
| Unix socket, keepalive | 58,900 | 25,100 | 172,500 | 53,800 | 170,300 | 136,600 |
| Unix socket, connection per request | 46,900 | 22,000 | 116,500 | 44,300 | 117,900 | 104,600 |
| TCP, keepalive | 52,100 | 23,800 | 151,800 | 48,700 | 137,500 | 127,000 |
| TCP, connection per request | 41,600 | 17,200 | 86,600 | 39,600 | 61,200 | 78,300 |

| Mean response time, back to back | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| No proxy | 0.13 ms | 0.10 ms | 0.07 ms | 0.16 ms | 0.05 ms | 0.08 ms |
| Unix socket, keepalive | 0.16 ms | 0.13 ms | 0.11 ms | 0.20 ms | 0.08 ms | 0.12 ms |
| Unix socket, connection per request | 0.18 ms | 0.15 ms | 0.12 ms | 0.21 ms | 0.10 ms | 0.14 ms |
| TCP, keepalive | 0.17 ms | 0.14 ms | 0.11 ms | 0.20 ms | 0.08 ms | 0.12 ms |
| TCP, connection per request | 0.19 ms | 0.16 ms | 0.11 ms | 0.22 ms | 0.11 ms | 0.15 ms |

| CPU time for a request, peak | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| No proxy | 0.07 ms | 0.16 ms | 0.02 ms | 0.09 ms | 0.01 ms | 0.02 ms |
| Unix socket, keepalive | 0.08 ms | 0.17 ms | 0.03 ms | 0.10 ms | 0.03 ms | 0.04 ms |
| Unix socket, connection per request | 0.11 ms | 0.19 ms | 0.04 ms | 0.12 ms | 0.05 ms | 0.05 ms |
| TCP, keepalive | 0.09 ms | 0.18 ms | 0.03 ms | 0.11 ms | 0.04 ms | 0.04 ms |
| TCP, connection per request | 0.12 ms | 0.28 ms | 0.06 ms | 0.13 ms | 0.10 ms | 0.07 ms |

What the tables show:

- **nginx's cost is for each request, so it weighs most on the servers
  that cost least.** uvicorn answered 277,000 requests a second alone,
  170,000 behind nginx over a Unix socket with connections kept open,
  and 61,000 over TCP with a connection for each request. Granian lost
  30 to 65% of its peak, gunicorn and Muru up to 30%.

- **Every request took 0.03 to 0.07 ms longer back to back** behind
  nginx, on every server.

- **Keeping connections open cost nginx less than a connection for each
  request, and a Unix socket less than TCP.** For Muru, keeping them
  open took the peak from 46,900 to 58,900 requests a second over a
  Unix socket.

- **The gap at peak narrows.** uvicorn and Granian behind nginx
  answered 1.1 to 3 times what Muru answered with nothing in front of
  it, where with nothing in front of any of them it was 4 to 5 times.

### Requests of uneven cost behind nginx

The same measurement as [above](#requests-of-uneven-cost), at the same
request rates:

```{image} images/performance/proxy-uneven-p90.svg
:alt: 90th percentile response time with 2 requests in 100 slow at 50 percent load, for each server with no proxy and behind nginx in four arrangements
:width: 100%
```

| 90th percentile, 2 in 100 slow | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| No proxy, 50% load | 1.3 ms | 42 ms | 6.5 ms | 1.4 ms | 87 ms | 48 ms |
| Unix socket, keepalive, 50% load | 1.2 ms | 11 ms | 6.0 ms | 1.2 ms | 1.7 ms | 34 ms |
| Unix socket, connection per request, 50% load | 1.4 ms | 1.4 ms | 570 ms | 1.4 ms | 1.0 ms | 560 ms |
| TCP, keepalive, 50% load | 1.4 ms | 9.6 ms | 5.5 ms | 2.2 ms | 1.5 ms | 34 ms |
| TCP, connection per request, 50% load | 1.5 ms | 2.4 ms | 6.3 ms | 1.5 ms | 1.1 ms | 38 ms |
| No proxy, 75% load | 6.4 ms | 76 ms | 12 ms | 10 ms | 99 ms | 75 ms |
| Unix socket, keepalive, 75% load | 6.3 ms | 42 ms | 7.7 ms | 5.9 ms | 49 ms | 51 ms |
| Unix socket, connection per request, 75% load | 6.8 ms | 18 ms | 490 ms | 16 ms | 5.9 ms | 490 ms |
| TCP, keepalive, 75% load | 6.5 ms | 32 ms | 6.2 ms | 54 ms | 25 ms | 55 ms |
| TCP, connection per request, 75% load | 9.6 ms | 51 ms | 13 ms | 20 ms | 9.4 ms | 62 ms |

What the table shows:

- **Behind nginx, the client's connections are nginx's.** The server
  sees only nginx's connections, and with a connection for each request
  a request reaches whichever worker process accepts it next, which is
  one that is not busy. gunicorn's and uvicorn's 90th percentile at half
  load fell from 42 and 87 ms to 1.0 to 2.4 ms, the same as Muru's.

- **With connections kept open, nginx sends a request on any connection
  it has idle,** whether or not the worker process at the other end is
  busy with another request. uvicorn's 90th percentile at half load was
  1.5 to 1.7 ms, gunicorn's 9.6 to 11 ms.

- **Granian's was 5.5 to 6.3 ms for WSGI and 34 to 38 ms for ASGI,**
  except over a Unix socket with a connection for each request. There
  its median was over 300 ms: one of its four processes accepted nearly
  every connection, and in a separate run used 8.2 seconds of CPU where
  the others used 0.7 seconds each.

  The cause is how Granian listens on Linux. On TCP each of its
  processes opens its own listening socket on the port, and the kernel
  spreads new connections evenly across them. On a Unix socket the
  kernel cannot do that, so Granian opens one listening socket that all
  its processes share, and each new connection goes to whichever process
  accepts it first. A process already busy with requests is awake to
  accept, so it keeps taking new connections while the idle ones miss
  them, and it ends up with far more work than it can do. With nginx
  keeping a pool of connections open there are few new connections, and
  how they are shared matters little.

- **Muru's was 1.2 to 2.2 ms in every arrangement** at half load.

- **At three quarters load the figures vary from run to run,** as they
  do with no proxy.

### What this means for a comparison

A server measured with nothing in front of it is not the server as it
is deployed behind a proxy. The proxy's cost for each request lowers
the peak of the fastest servers most, and how the proxy reaches the
server changes how a slow request holds up the others, for better or
worse. Measure a server behind the proxy it will be deployed behind,
configured as it will be.

## Benchmarking your own application

A measurement of your application under your traffic is worth more than
any published figure, this page's included.

1. **Use your handlers and your mix of requests.** Take a few
   representative paths in the proportions they are requested, with the
   database and the services they call, or stand-ins that take as long.

2. **Measure the arrangement you will deploy.** Put the proxy that will
   be in front of the server in front of it, configured as it will be,
   and run Muru under `muructl serve` or the daemon, not `muructl run`.
   [Behind a proxy](#behind-a-proxy) and
   [Measure Muru as it is deployed](#measure-muru-as-it-is-deployed)
   show how much either changes the figures.

3. **Keep the load generator off the server's CPU.** Run it on another
   machine. Where that cannot be done, pin it to cores of its own and
   record how much CPU it used, and treat the result as a lower bound.

4. **Find the capacity, then measure below it.** Raise the request rate
   until the response time climbs without settling. Then run at 50% and
   75% of that rate, at a fixed rate and for several minutes, and record
   the median, the 95th and the 99th percentile.

5. **Run once through a deploy.** Deploy a new release in the middle of
   a run and count the failed requests and the longest response.

6. **Run once with uneven costs.** Add a path that takes a hundred
   times as long as the others to one request in a hundred, and watch
   the tail of the fast requests.

7. **Repeat each run.** The difference between two runs of the same
   server is the smallest difference between two servers that means
   anything.

With Muru, read the request phases for each run as well as the totals.
`queue` rising says the workers were all busy, `gil` and `loop` say
requests waited inside a worker, and `handler` is the application's own
time. [Reading the phases](howto/metrics.md#reading-the-phases) lists
what each means and what to change, and the
[scaling guide](howto/scaling.md) covers the settings.

## Where the figures come from

Every figure on this page was measured on Linux, in a virtual machine
of 8 CPUs (Ubuntu, kernel 6.8, arm64) on a Mac mini M4. The servers,
and nginx where it was in front of them, were kept to 6 of the CPUs and
the load generator, oha 1.16.0, to the other 2, so the load generator
took no CPU from the servers. Each
figure is the median of two or three runs of 10 to 20 seconds.

The servers ran on CPython 3.15.3 with the GIL: Muru 0.1.0a47, gunicorn
27.0.1, uvicorn 0.56.0 with uvloop 0.24.0 and httptools 0.9.0, and
Granian 2.8.10, with nginx 1.24.0 in front of them in
[Behind a proxy](#behind-a-proxy) alone. Muru ran under the daemon,
`muructl daemon run` with the application applied, with its access log
and compression off, and the other servers logged nothing for a
request.

Every request was answered 200, except in one run of Muru behind nginx
over a Unix socket with a connection for each request, where 36 of
24,838 were not. Six more runs of the same load answered every request
200.

A virtual machine on one desktop computer is not a server in a data
centre. The figures compare the servers with each other on that
machine, and the differences between them are what to read, not the
absolute numbers. Waking a sleeping process costs more inside a virtual
machine than outside one, which weighs on Muru's idle and back to back
figures more than on the others'.

The application, the script that ran the measurements and the script
that drew the charts are in the `bench/pages` directory of Muru's
source.

### Do not benchmark servers on macOS

These figures were first taken on macOS, and were wrong in ways that
changed the conclusions. macOS is a fine place to develop, and a poor
one to measure servers:

- **Connections are shared unevenly among processes.** When several
  worker processes accept on one listening socket, macOS gives most new
  connections to one of them. With 256 connections and 4 worker
  processes, one Granian worker held over 200 of them and ran at a full
  core while the others sat nearly idle, and its median response time
  was a hundred times what the same test gave on Linux, where the
  workers held 58 to 68 each. gunicorn and uvicorn were affected less,
  and still enough to change their figures.

- **Ports run out.** A server or load generator that opens a connection
  for each request uses up the ephemeral ports within seconds, since a
  closed connection's port is held for a time before it can be used
  again, and the requests that follow fail to connect. The run after it
  is affected too.

- **Timers are coarse for idle processes.** macOS delays the wake-ups
  of a process that is mostly asleep to save power, which adds up to
  milliseconds to a request at a low request rate.

- **Cores are not alike.** On Apple silicon the system moves work
  between performance and efficiency cores as it sees fit, and a
  process cannot be kept to chosen cores.

A result from macOS can say that one build of a server is faster than
another build of the same server on the same machine. It cannot say how
two servers compare, or how either behaves where it is deployed.
