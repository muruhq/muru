# Performance and benchmarks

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

- **The time before the application is called.** Routing at the edge,
  the crossing to the worker and building the environ or scope add up
  to tens of microseconds for each request.

- **Waking two processes.** At a low request rate both the edge and the
  worker have gone to sleep between requests, and each takes time to
  wake. A request to an idle server therefore takes longer than one to
  a busy server, by a few hundred microseconds.

- **CPU for each request.** Two processes handle each request, so Muru
  uses more CPU for a request with no application than one process
  does. At saturation on a hello-world handler that is lower peak
  throughput.

```{admonition} Placeholder: table
:class: note

**Shows:** time from the client sending a request to the application
being called, with the server back to back and at an idle rate (300
requests a second), for WSGI and ASGI, and the CPU time per request at
saturation. Muru beside a server whose workers accept connections
themselves, same number of processes.

**Each figure names:** Muru's version, the other server's version, the
machine, and a link to the result it came from.

**Needs:** a rerun of the hello-world and idle-rate suites on the
current release, with the request phases as the source of Muru's
figures.
```

Muru reports this cost for every request it serves. The `edge`,
`transit`, `prepare` and `return` phases of
[`muru_request_phase_seconds`](howto/metrics.md#where-a-requests-time-goes)
are Muru's own time, apart from the waits and from the application.

## When that cost matters

A fixed cost matters in proportion to what it is added to. Added to a
handler that returns at once it is most of the request. Added to a
handler that takes a millisecond it is a few percent, and to one that
takes 20 ms it is too small to find among the run to run differences of
the same server.

```{admonition} Placeholder: chart
:class: note

**Shows:** the server's share of the response time (y) against the
handler's own time, from 0 to 100 ms (x), one line for WSGI and one for
ASGI, at a load below capacity.

**Reader takes away:** the handler time past which the server's cost is
a small share of a request.

**Needs:** the handler-time sweep of the benchmark harness on the
current release.
```

```{admonition} Placeholder: figure
:class: note

**Shows:** the request rate for each core and the handler time below
which the difference between servers is within the variation between
runs.

**Needs:** the same sweep, with repeated runs to give the variation.
```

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

```{admonition} Placeholder: chart
:class: note

**Shows:** the 99th percentile response time of the fast requests in a
mix of fast and slow requests (most fast, a few slow), at 50%, 75% and
90% of capacity, for Muru and for a server whose workers accept
connections themselves, same processes and threads.

**Reader takes away:** whether a shared queue shortens the tail when
request costs are uneven, and by how much.

**Needs:** a suite with uneven request costs in the benchmark harness.
The two paragraphs above stand or fall with what it shows.
```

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

```{admonition} Placeholder: link
:class: note

**Shows:** where the published benchmark results are, with their charts
and result files, for figures that change with each release.

**Needs:** a public home for the benchmark results.
```
