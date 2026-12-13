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
| Mean response time, back to back | 0.14 ms | 0.10 ms | 0.07 ms | 0.17 ms | 0.05 ms | 0.09 ms |
| Mean response time, idle | 0.80 ms | 0.63 ms | 0.40 ms | 1.05 ms | 0.46 ms | 0.52 ms |
| Requests a second, peak | 34,900 | 23,900 | 231,300 | 33,300 | 231,900 | 202,700 |
| CPU time for a request, back to back | 0.17 ms | 0.09 ms | 0.04 ms | 0.21 ms | 0.03 ms | 0.05 ms |
| CPU time for a request, peak | 0.13 ms | 0.16 ms | 0.02 ms | 0.15 ms | 0.02 ms | 0.02 ms |
| Muru's own phases, back to back | 0.07 ms | | | 0.06 ms | | |
| Muru's own phases, idle | 0.37 ms | | | 0.38 ms | | |

How each server was run:

| Server | Configuration |
| --- | --- |
| Muru WSGI | `muructl run`, 4 worker processes of 4 threads |
| Muru ASGI | `muructl run`, 4 worker processes, one event loop each |
| gunicorn | 4 worker processes of the `gthread` class, 4 threads each |
| Granian WSGI | 4 worker processes, `--blocking-threads 4` |
| uvicorn | 4 worker processes, with uvloop and httptools |
| Granian ASGI | 4 worker processes |

What the table says of Muru:

- **Back to back,** a request takes 0.04 to 0.12 ms longer than on the
  other servers, of which 0.06 to 0.07 ms is Muru's own phases.

- **Idle,** it takes 0.2 to 0.6 ms longer, with 0.4 ms in Muru's own
  phases: the edge and the worker each being woken, twice.

- **At peak,** Muru answers about 35,000 requests a second where
  Granian and uvicorn answer over 200,000. Muru spends 0.13 to 0.15 ms
  of CPU on a request that does nothing, and they spend 0.02 ms.

[Where the figures come from](#where-the-figures-come-from) gives the
versions, the machine and the limits of the method.

Muru reports this cost for every request it serves. The `edge`,
`transit`, `prepare` and `return` phases of
[`muru_request_phase_seconds`](howto/metrics.md#where-a-requests-time-goes)
are Muru's own time, apart from the waits and from the application.

## When that cost matters

A fixed cost matters in proportion to what it is added to. Added to a
handler that returns at once it is a third of the request and more.
Added to a handler that takes a millisecond it is about a tenth, to one
that takes 5 ms about 2%, and to one that takes 20 ms about half of one
percent.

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
| 0 ms | 0.28 ms | 37% | 0.38 ms | 35% |
| 1 ms | 0.12 ms | 11% | 0.11 ms | 8% |
| 5 ms | 0.09 ms | 1.8% | 0.15 ms | 2.0% |
| 20 ms | 0.10 ms | 0.5% | 0.16 ms | 0.6% |

Muru's own time is larger for the handler that does nothing because
half of that handler's capacity is 13,000 requests a second, which
keeps the edge busy. Nearer capacity the shares stay of the same order
and vary more from one measurement to the next.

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

With every request costing the same, the medians are alike and Muru's
slowest requests are slower than the others':

| Response time, even costs | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| Median, 50% load | 1.2 ms | 0.8 ms | 0.8 ms | 1.2 ms | 0.8 ms | 0.8 ms |
| 90th percentile, 50% load | 1.4 ms | 1.5 ms | 1.6 ms | 1.9 ms | 1.6 ms | 1.5 ms |
| 99th percentile, 50% load | 14 ms | 2.5 ms | 2.5 ms | 12 ms | 5.0 ms | 3.8 ms |
| Median, 75% load | 1.2 ms | 0.9 ms | 0.9 ms | 1.4 ms | 0.9 ms | 0.9 ms |
| 90th percentile, 75% load | 5.6 ms | 1.8 ms | 1.7 ms | 9.1 ms | 1.7 ms | 1.8 ms |
| 99th percentile, 75% load | 45 ms | 9.9 ms | 2.7 ms | 29 ms | 20 ms | 8.1 ms |

With 2 requests in 100 slow, which is what the chart shows, the 99th
percentile is the slow requests themselves, so the median and the 90th
percentile are the ones that say what happened to the fast requests:

| Response time, 2 in 100 slow | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| Median, 50% load | 1.2 ms | 0.9 ms | 0.8 ms | 1.2 ms | 1.2 ms | 1.0 ms |
| 90th percentile, 50% load | 1.6 ms | 34 ms | 6.2 ms | 4.4 ms | 100 ms | 46 ms |
| 99th percentile, 50% load | 65 ms | 90 ms | 61 ms | 78 ms | 189 ms | 98 ms |
| Median, 75% load | 1.3 ms | 1.6 ms | 1.6 ms | 1.5 ms | 1.6 ms | 2.1 ms |
| 90th percentile, 75% load | 20 ms | 69 ms | 18 ms | 70 ms | 78 ms | 73 ms |
| 99th percentile, 75% load | 85 ms | 139 ms | 131 ms | 154 ms | 168 ms | 161 ms |

What the measurement shows:

- **At half load a fast request on Muru was seldom held up by a slow
  one.** Its 90th percentile stayed within a few milliseconds, where the
  other servers' was 6 to 100 ms.

- **At three quarters the difference narrows.** For WSGI, Muru and
  Granian are alike and gunicorn is slower. For ASGI all three are
  alike: an ASGI request is given to a worker's event loop at once on
  every server, and waits behind whatever that loop is running.

- **With even costs the shared queue buys nothing,** and Muru's 99th
  percentile is the longest of the three.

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

## Benchmarking your own application

A measurement of your application under your traffic is worth more than
any published figure, this page's included.

1. **Use your handlers and your mix of requests.** Take a few
   representative paths in the proportions they are requested, with the
   database and the services they call, or stand-ins that take as long.

2. **Keep the load generator off the server's CPU.** Run it on another
   machine. Where that cannot be done, pin it to cores of its own and
   record how much CPU it used, and treat the result as a lower bound.

3. **Find the capacity, then measure below it.** Raise the request rate
   until the response time climbs without settling. Then run at 50% and
   75% of that rate, at a fixed rate and for several minutes, and record
   the median, the 95th and the 99th percentile.

4. **Run once through a deploy.** Deploy a new release in the middle of
   a run and count the failed requests and the longest response.

5. **Run once with uneven costs.** Add a path that takes a hundred
   times as long as the others to one request in a hundred, and watch
   the tail of the fast requests.

6. **Repeat each run.** The difference between two runs of the same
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
of 8 CPUs (Ubuntu, kernel 6.8, arm64) on a Mac mini M4. The servers
were kept to 6 of the CPUs and the load generator, oha 1.16.0, to the
other 2, so the load generator took no CPU from the servers. Each
figure is the median of two or three runs of 10 to 20 seconds.

The servers ran on CPython 3.15.2 with the GIL: Muru 0.1.0a46, gunicorn
27.0.1, uvicorn 0.55.0 with uvloop 0.24.0 and httptools 0.9.0, and
Granian 2.8.9. Muru ran under `muructl run` with its access log,
reloading, toolbar and tracing off, and the other servers logged
nothing for a request. No server sat behind a proxy.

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
