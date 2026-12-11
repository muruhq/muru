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
  crossing back add up to some tens of microseconds for each request.

- **Waking two processes.** At a low request rate both the edge and the
  worker have gone to sleep between requests, and each takes time to
  wake. A request to an idle server therefore takes longer than one to
  a busy server, by a few tenths of a millisecond.

- **CPU for each request.** Two processes handle each request, so Muru
  uses more CPU for a request with no application than one process
  does. At saturation on a hello-world handler that is lower peak
  throughput.

Measured with a handler that returns 14 bytes, 4 worker processes,
and one client connection sending each request as the last is answered,
and then with 300 requests a second, where every request finds the
processes asleep:

| | Muru WSGI | Muru ASGI | Granian WSGI | Granian ASGI |
| --- | --- | --- | --- | --- |
| Mean response time, back to back | 0.070 ms | 0.105 ms | 0.045 ms | 0.066 ms |
| Mean response time, at 300 requests a second | 0.44 ms | 0.60 ms | 0.24 ms | 0.40 ms |
| CPU time for a request, back to back | 0.059 ms | 0.085 ms | 0.026 ms | 0.035 ms |
| Muru's own phases, back to back | 0.023 ms | 0.025 ms | | |
| Muru's own phases, at 300 requests a second | 0.15 ms | 0.14 ms | | |

Granian is a server whose worker processes accept connections
themselves, so the difference between the columns is the second
process: about 0.03 ms for a request when the processes are awake, 0.2
ms when both have to be woken, and about twice the CPU time for a
request that does nothing.

[Where the figures come from](#where-the-figures-come-from) gives the
versions, the machine and the limits of the method.

Muru reports this cost for every request it serves. The `edge`,
`transit`, `prepare` and `return` phases of
[`muru_request_phase_seconds`](howto/metrics.md#where-a-requests-time-goes)
are Muru's own time, apart from the waits and from the application.

## When that cost matters

A fixed cost matters in proportion to what it is added to. Added to a
handler that returns at once it is a sixth to a third of the request. Added to a
handler that takes a millisecond it is a few percent, and to one that
takes 20 ms it is too small to find among the run to run differences of
the same server.

```{image} images/performance/muru-share.svg
:alt: Muru's own time as a percentage of the response time, by the handler's CPU time, for WSGI and ASGI at 50, 75 and 90 percent of capacity
:width: 100%
```

The handler burns 0, 1, 5 or 20 ms of Python, from 4 processes, at a
half, three quarters and nine tenths of what that handler's capacity
was measured to be. Muru's own time is its `edge`, `connect`,
`transit`, `prepare` and `return` phases, as a share of the mean
response time the client saw.

| Handler CPU | Muru's own time, WSGI | Share of the response, WSGI | Muru's own time, ASGI | Share of the response, ASGI |
| --- | --- | --- | --- | --- |
| 0 ms | 0.16 ms | 16% | 0.18 ms | 19% |
| 1 ms | 0.04 ms | 2.8% | 0.04 ms | 2.9% |
| 5 ms | 0.03 ms | 0.5% | 0.03 ms | 0.6% |
| 20 ms | 0.04 ms | 0.2% | 0.04 ms | 0.2% |

The table is the 50% panel. Muru's own time is larger for the handler
that does nothing because half of that handler's capacity is over
20,000 requests a second, which keeps every core busy.

Two runs of the same server on the same machine do not give the same
figure. In these measurements, repeats of a cell differed in requests a
second by 1.2% at the median and by 4% or more in one cell in ten. A
server cost of 3% of the response time, as at 1 ms of handler time, is
about the size of that variation, and below it from there on.

The cost dominates in two kinds of workload:

- **Very high rates of near-empty requests.** A service that answers
  tens of thousands of requests a second for each core, each with
  almost no work, spends most of its CPU in the server.

- **Response time budgets in tens of microseconds.** Where the whole
  budget for a request is under a tenth of a millisecond, a second
  process on the path is a large part of it.

For those, a server whose worker processes accept connections
themselves does less work for each request, and may suit better.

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
process accepts connections itself, a request is with a worker from the
moment it is accepted, and waits there even while another worker is
free.

In the measurement below, a fast request on Muru was seldom held up by
a slow one, and on the two servers whose workers accept connections
themselves one fast request in ten took tens of milliseconds.

```{image} images/performance/uneven-p90.svg
:alt: 90th percentile response time with 2 requests in 100 slow, for Muru and gunicorn serving WSGI and Muru and uvicorn serving ASGI, at 50 and 75 percent load
:width: 100%
```

The measurement was made twice, at the same request rates. In the
first every request burns 1 ms of Python. In the second, 2 requests in
100, drawn at random, burn 50 ms more. Each server runs 4 processes,
with 4 threads each for WSGI, and the servers of an interface are given
the same request rate: a half and three quarters of the lowest capacity
among them.

With every request costing the same, the servers are close:

| Response time, even costs | Muru WSGI | gunicorn | Muru ASGI | uvicorn |
| --- | --- | --- | --- | --- |
| Median, 50% load | 1.3 ms | 1.3 ms | 1.3 ms | 1.0 ms |
| 90th percentile, 50% load | 1.7 ms | 1.7 ms | 1.7 ms | 1.8 ms |
| 99th percentile, 50% load | 2.0 ms | 2.9 ms | 2.0 ms | 2.6 ms |
| Median, 75% load | 1.4 ms | 1.4 ms | 1.5 ms | 1.0 ms |
| 90th percentile, 75% load | 1.7 ms | 2.3 ms | 2.2 ms | 1.8 ms |
| 99th percentile, 75% load | 2.9 ms | 5.2 ms | 27 ms | 2.6 ms |

With 2 requests in 100 slow, which is what the chart shows, they are
not. The 99th percentile is then the slow requests themselves, so the
median and the 90th percentile are the ones that say what happened to
the fast requests:

| Response time, 2 in 100 slow | Muru WSGI | gunicorn | Muru ASGI | uvicorn |
| --- | --- | --- | --- | --- |
| Median, 50% load | 1.3 ms | 1.5 ms | 1.3 ms | 1.1 ms |
| 90th percentile, 50% load | 1.7 ms | 45 ms | 1.7 ms | 57 ms |
| 99th percentile, 50% load | 66 ms | 126 ms | 61 ms | 114 ms |
| Median, 75% load | 1.5 ms | 15 ms | 1.6 ms | 4.1 ms |
| 90th percentile, 75% load | 9.3 ms | 85 ms | 31 ms | 89 ms |
| 99th percentile, 75% load | 75 ms | 179 ms | 95 ms | 162 ms |

Each figure is from one run of 10 seconds, so any one of them can move
from run to run, as the 27 ms for Muru's ASGI workers with even costs
may have. The difference to read is the one that holds across the
second table.

For an ASGI application the picture differs, because a worker is given
many requests at once:
[WSGI vs ASGI](wsgi-vs-asgi.md) covers where requests wait under each
model.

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

Every figure on this page is from one machine, a Mac mini M4 with 10
cores running macOS, with the load generator (oha 1.16.0) on the same
machine. They compare servers with each other on that machine, and the
load generator took CPU from all of them. Figures from Linux, where
servers are deployed, would differ.

One difference is known. When worker processes accept connections
themselves, macOS shares new connections among them less evenly than
Linux does: with 256 connections and 4 processes, one process of
gunicorn or uvicorn held about 100 of them on macOS and about 80 on
Linux. The more uneven the share, the longer requests wait at the
busiest process, so the figures for requests of uneven cost are wider
apart here than they would be on Linux.

The servers ran on CPython 3.15 with the GIL: Muru 0.1.0a46, Granian
2.8.7, gunicorn 26.2.0 and uvicorn 0.54.0, each with 4 worker
processes. The runs, by the name of the benchmark suite:

| Figures | Suite | Run |
| --- | --- | --- |
| What Muru costs a request | `idle` | `20261210T214846Z` |
| Muru's share of the response time | `share` | `20261210T211824Z` |
| Requests of uneven cost | `uneven` | `20261210T213750Z` |

```{admonition} Placeholder: link
:class: note

**Shows:** where the published benchmark results are, with their charts
and result files, so that each run above links to its files.

**Needs:** a public home for the benchmark results.
```
