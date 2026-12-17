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

The table below compares Muru with gunicorn, uvicorn and Granian,
measured on Linux with a handler that returns 14 bytes. Each server was
measured three ways:

- **Back to back:** one client connection sends a request, waits for
  the answer, and sends the next at once. This is the time one request
  takes when the server is awake and has nothing else to do.
- **Idle:** 300 requests a second over 8 connections. At that rate the
  server's processes go to sleep between requests, so every request
  finds them asleep and has to wake them.
- **Peak:** 64 connections, each sending its next request as soon as
  the last is answered, so the server answers as many as it can. This
  is the figure a hello-world benchmark reports.

The rows give the mean response time back to back and idle, the most
requests a second at peak, and the CPU time the server used for each
request back to back and at peak. The last two rows are, for Muru
alone, how much of the response time was Muru's own phases: its time
on the request apart from the application and from waiting.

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

- **Back to back, a request on Muru takes 0.03 to 0.11 ms longer than
  on the other servers.** 0.06 ms of that is Muru's own phases: routing
  at the edge, the crossing to the worker and back, and building the
  environ or scope.

- **Idle, a request on Muru takes 0.1 to 0.6 ms longer.** 0.25 to
  0.32 ms of it is Muru's own phases, most of it the time to wake the
  edge and the worker from sleep as the request passes through each.

- **At peak, Muru answers 55,000 to 59,000 requests a second, where
  Granian and uvicorn answer 220,000 to 280,000.** Muru spends 0.07 to
  0.09 ms of CPU on a request that does nothing, because two processes
  handle it, and they spend 0.01 to 0.02 ms. gunicorn answers 23,900.

[Where the figures come from](#where-the-figures-come-from) gives the
versions, the machine and the limits of the method.

Muru reports this cost for every request it serves. The `edge`,
`transit`, `prepare` and `return` phases of
[`muru_request_phase_seconds`](howto/metrics.md#where-a-requests-time-goes)
are Muru's own time, apart from the waits and from the application.

### Measure Muru as it is deployed

`muructl run` is the development command, and it is made for
development alone. It does a good deal of work to help while an
application is written: it reloads the application when its code
changes, puts the [toolbar](howto/toolbar.md) into HTML pages, writes
each request to the terminal, and can trace requests and report what
each load of the application imports. Each of these can be turned off.

One cannot. A development run keeps a record of every request it serves,
which is what the [dashboard's](howto/dashboard.md) request pages, the
toolbar and `muructl debug request` show. For each request, the edge
copies the request's headers into the record with secret values masked,
notes where the request was routed and how long each part took, keeps
the record in memory, and adds `Server-Timing` and `Muru-Request-Link`
headers to the response. The worker collects the log lines the request
wrote, the panels added to it and the modules it loaded for the first
time, and sends them to the edge after the response.

That work is the price of seeing each request in full while developing,
and it is not done in production. Muru runs an application in
production in two ways: `muructl serve` in a container, and the daemon
on a machine. Neither keeps these records.

The table gives the same measurements as above for all three, with
`muructl run`'s access log, reloading, toolbar, tracing and import
report turned off, so what is left is the record. The last row is
Muru's own phases for a handler that does nothing, sent requests at
half of the most it could answer:

| 14 byte response | WSGI, `run` | WSGI, `serve` | WSGI, daemon | ASGI, `run` | ASGI, `serve` | ASGI, daemon |
| --- | --- | --- | --- | --- | --- | --- |
| Mean response time, back to back | 0.14 ms | 0.13 ms | 0.13 ms | 0.17 ms | 0.16 ms | 0.16 ms |
| Mean response time, idle | 0.62 ms | 0.56 ms | 0.54 ms | 1.29 ms | 1.02 ms | 1.01 ms |
| Requests a second, peak | 39,500 | 63,200 | 59,300 | 34,200 | 56,600 | 55,400 |
| CPU time for a request, peak | 0.12 ms | 0.07 ms | 0.07 ms | 0.15 ms | 0.09 ms | 0.09 ms |
| Muru's own time, empty handler at half of capacity | 0.28 ms | 0.21 ms | 0.22 ms | 0.33 ms | 0.27 ms | 0.27 ms |

`muructl serve` and the daemon measured alike. `muructl run` answered
about 35 to 40% fewer requests a second at peak, and used more CPU for
each request: 0.12 against 0.07 ms under WSGI, and 0.15 against
0.09 ms under ASGI. Both the edge and the workers used more CPU for a
request, and profiles of each under `muructl run` put the difference in
the request's record.

The record costs a few hundredths of a millisecond a request, so it
shows only where the handler does almost nothing. With a handler that
computes for a millisecond or more, the three measured alike.

Never benchmark Muru under `muructl run`. A figure from it is the cost
of the development command's help, not of Muru as it serves an
application. Benchmark it under `muructl serve` or the daemon,
configured as it will be deployed.

## When that cost matters

A fixed cost matters in proportion to what it is added to. Added to a
handler that returns at once it is a quarter of the request. Added to a
handler that takes a millisecond it is about 7%, to one that takes 5 ms
about 1%, and to one that takes 20 ms under half of one percent.

```{image} images/performance/muru-share.svg
:alt: Muru's own time as a percentage of the response time, by the handler's CPU time, for WSGI and ASGI at 50 percent of capacity
:width: 80%
```

The handler in this measurement computes in Python for 0, 1, 5 or
20 ms. It was served from 4 worker processes, of 4 threads each for
WSGI, and sent requests at a steady rate of half the most that 4
workers served of that handler. The table gives Muru's own time for a
request, its `edge`, `connect`, `transit`, `prepare` and `return`
phases together, and that time as a share of the mean response time
the client saw:

| Handler CPU | Muru's own time, WSGI | Share of the response, WSGI | Muru's own time, ASGI | Share of the response, ASGI |
| --- | --- | --- | --- | --- |
| 0 ms | 0.22 ms | 24% | 0.27 ms | 26% |
| 1 ms | 0.08 ms | 6.8% | 0.08 ms | 6.9% |
| 5 ms | 0.07 ms | 1.2% | 0.07 ms | 1.3% |
| 20 ms | 0.08 ms | 0.3% | 0.08 ms | 0.4% |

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

At that scale, though, Python itself is a large part of the cost, and
choosing a faster Python server only goes so far. A Python handler that
does real work, such as parsing a request, querying a cache and
building a response, takes tens of microseconds before it has waited on
anything, which is as much as the fastest Python servers take for the
rest of the request. Whichever server runs it, the interpreter sets a
floor under every request.

So a service whose main need is very high throughput at very low
latency is often better written in a compiled language such as Rust or
Go, where the handler and the server together take a fraction of what
the Python handler takes alone. A common arrangement keeps the
application in Python and moves only the few hot endpoints that need it
into a service of their own in such a language. Python, and Muru, suit
the far more common application whose requests spend milliseconds in
its own code, its database and the services it calls, where the
server's share is small, as the table above shows.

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

The measurement was made twice, with the servers configured as in the
table above, each with 4 worker processes:

- **Even costs:** every request computes in Python for 1 ms.
- **2 in 100 slow:** the same, except that 2 requests in 100, chosen at
  random, compute for 50 ms more.

The requests were sent as **visits**. A visit is one connection that
sends two requests, the second when the first is answered, and then
closes. New visits arrived at a steady rate, whether or not the earlier
ones had finished. This stands for people using a site: each opens a
page, the browser asks the application for the page and for something
the page needs, and the person then reads. [How the clients
connect](#how-the-clients-connect-changes-the-result) below says why it
was done this way and what difference it makes.

The servers of an interface were all sent the same number of requests a
second: half and then three quarters of the lowest capacity among them.
The capacities were close together. With 2 requests in 100 slow, the
three WSGI servers answered between 1,440 and 1,730 requests a second
at most, and the three ASGI servers between 1,770 and 1,800.

```{image} images/performance/uneven-p90.svg
:alt: 90th percentile response time with 2 requests in 100 slow, for Muru, gunicorn and Granian serving WSGI and Muru, uvicorn and Granian serving ASGI, at 50 and 75 percent load
:width: 100%
```

With every request costing the same, there is little to wait behind,
and the servers performed much alike. The 99th percentile, the time
within which all but one request in a hundred were answered, was under
7 ms on every server but Granian ASGI, where it was 12 ms at three
quarters load:

| Response time, even costs | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| Median, 50% load | 1.0 ms | 1.2 ms | 1.0 ms | 1.0 ms | 0.9 ms | 1.0 ms |
| 90th percentile, 50% load | 1.3 ms | 2.4 ms | 1.8 ms | 1.3 ms | 1.8 ms | 1.9 ms |
| 99th percentile, 50% load | 1.5 ms | 4.0 ms | 2.8 ms | 1.5 ms | 2.4 ms | 3.0 ms |
| Median, 75% load | 1.0 ms | 1.4 ms | 1.0 ms | 1.2 ms | 1.0 ms | 2.4 ms |
| 90th percentile, 75% load | 1.2 ms | 3.4 ms | 2.6 ms | 2.0 ms | 2.0 ms | 6.4 ms |
| 99th percentile, 75% load | 1.9 ms | 6.6 ms | 4.0 ms | 3.3 ms | 3.0 ms | 12 ms |

With 2 requests in 100 slow, which is what the chart shows, the 99th
percentile is mostly the slow requests themselves: they take over 51 ms
however a server handles them. The median and the 90th percentile are
made of fast requests, so they show whether a fast request was held up
behind a slow one. A fast request takes about 1 ms, and anything well
above that is time it spent waiting:

| Response time, 2 in 100 slow | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| Median, 50% load | 1.1 ms | 1.2 ms | 1.0 ms | 1.1 ms | 1.0 ms | 1.3 ms |
| 90th percentile, 50% load | 1.3 ms | 1.6 ms | 6.4 ms | 1.4 ms | 1.8 ms | 51 ms |
| 99th percentile, 50% load | 62 ms | 72 ms | 69 ms | 60 ms | 60 ms | 98 ms |
| Median, 75% load | 1.2 ms | 1.4 ms | 1.3 ms | 1.4 ms | 1.1 ms | 21 ms |
| 90th percentile, 75% load | 6.4 ms | 21 ms | 11 ms | 14 ms | 13 ms | 120 ms |
| 99th percentile, 75% load | 76 ms | 87 ms | 102 ms | 83 ms | 66 ms | 233 ms |

What the measurement shows:

- **At half load, Muru, gunicorn and uvicorn seldom held a fast request
  up.** Nine requests in ten were answered within 2 ms on all of them.
  They get there differently. Muru's edge gives each request to a
  worker with room for it. gunicorn's and uvicorn's processes all wait
  on one listening socket, and a process that is busy computing is
  slower to accept than one that is free, so a new connection usually
  goes to a free one.

- **That holds only for requests that compute.** When requests mostly
  wait, as on a database, a process with many requests in hand is as
  quick to accept as an idle one, and on gunicorn and uvicorn one
  process can end up with nearly every connection.
  [WSGI vs ASGI](wsgi-vs-asgi.md#asgi-with-synchronous-code) measures
  it.

- **Granian's requests waited more, and most under ASGI.** Each Granian
  process has a listening socket of its own, and Linux spreads new
  connections evenly across them, whether or not the process behind one
  is busy. A connection that lands on a process computing a slow request
  waits for it. Under WSGI that process's other threads still take turns
  running Python, so a fast request waits a few milliseconds. Under ASGI
  the event loop runs one thing at a time, so it waits for the slow
  request to finish.

- **At three quarters load, every server held some fast requests up.**
  With more workers busy at once there is less often a free one to
  choose. Muru's 90th percentile was 6.4 ms under WSGI, the lowest of
  the three WSGI servers. Under ASGI Muru and uvicorn came out level, at
  14 and 13 ms.

- **Near capacity the figures vary from one run to the next, most of
  all under ASGI.** Muru ASGI's three runs at three quarters load gave 9,
  14 and 42 ms, and uvicorn's 6, 13 and 14 ms. An ASGI request is given
  to a worker's event loop at once, and waits behind whatever that loop
  is running, and how often that happens in a run of 15 seconds is
  largely chance. Differences of that size do not rank two servers.

Each figure is the median of three runs of 15 seconds.

For an ASGI application whose handlers compute, [ASGI with handlers that
compute](wsgi-vs-asgi.md#asgi-with-handlers-that-compute) says what to
do about it.

### How the clients connect changes the result

Load generators such as `oha`, `wrk` and `hey` open a fixed number of
connections when they start and, unless told otherwise, send every
request of the run over those same connections. Real visitors do not
behave like that. A visitor's connection carries a handful of requests
and is then idle until the browser or the server closes it, and the next
visitor brings a new one.

The difference matters because of what a connection is tied to. On
gunicorn, uvicorn and Granian a connection belongs to the process that
accepted it. With connections that stay open for the whole run, each
process keeps the share of them it started with. When a process is
busy, the requests on its connections wait for it, while other processes
sit idle, and that goes on for the whole run. Connections that come and
go give the server a fresh chance to place each one.

Muru does not tie requests to a process in this way, because its edge
chooses a worker for each request, not for each connection. **So a benchmark over connections
kept open favours Muru, and makes the other servers look worse than
they are.** The same is true of any server or proxy that hands out
single requests.

That is so for visitors who connect to the server directly. Behind a
proxy that keeps a pool of connections to the server open, part of the
effect is real, however the visitors connect, and [Requests of uneven
cost behind nginx](#requests-of-uneven-cost-behind-nginx) measures it.

The chart and table show by how much. Each server was sent the same
requests at the same rate twice, without restarting it in between: as
visits of two requests, and over 256 connections kept open for the
whole run:

```{image} images/performance/connections-p90.svg
:alt: 90th percentile response time with 2 requests in 100 slow at 75 percent load, for each server, sent as visits of two requests and over 256 connections kept open
:width: 100%
```

| 90th percentile, 2 in 100 slow, 75% load | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| Visits of 2 requests | 6.4 ms | 21 ms | 11 ms | 14 ms | 13 ms | 120 ms |
| 256 connections kept open | 6.5 ms | 109 ms | 18 ms | 53 ms | 116 ms | 132 ms |

Over kept-open connections gunicorn's 90th percentile was five times
what it was with visits, and uvicorn's nine times. Muru WSGI's was the
same. Muru ASGI's was higher too, in all three runs: 44 to 62 ms, where
the visits gave 9 to 42 ms. The connections are unlikely to be the
cause, as its edge places each request. Its figure over kept-open
connections is close to its 46 ms for visits of one request, in the
next table, and in both of those each request arrives on its own, not
straight after another. gunicorn and uvicorn were several times slower
over kept-open connections than with visits of any length.

Two requests to a visit is a judgement. A browser opens several
connections to a site and spreads a page's requests across them, and a
site usually serves its static files from elsewhere, so the application
itself sees few requests on each connection. To show how much the number
matters, the same load was also sent as visits of one request and of
six:

| 90th percentile, 2 in 100 slow, 75% load | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| Visits of 1 request | 6.4 ms | 22 ms | 20 ms | 46 ms | 31 ms | 185 ms |
| Visits of 2 requests | 6.4 ms | 21 ms | 11 ms | 14 ms | 13 ms | 120 ms |
| Visits of 6 requests | 2.1 ms | 5.2 ms | 8.2 ms | 4.4 ms | 4.1 ms | 76 ms |

With more requests to a visit, the requests of one visit follow each
other instead of arriving on their own, which evens out the load, and
every server's figure falls. Muru's stayed the lowest of the three WSGI
servers', and Granian's the highest of the three ASGI servers'.

### Connections left idle

A browser does not close a connection when a page has loaded. It leaves
it open in case another request follows, and the server closes it after
a time without one. A busy site therefore holds many connections that
are doing nothing.

Here the visits of two requests were sent again at half load, and each
left its connection open for 5 seconds after its second request, or
until the server closed it. That kept about 1,800 idle connections open
under WSGI and 2,200 under ASGI, unless the server closed them sooner:

| 90th percentile, 2 in 100 slow, 50% load | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| Connections closed at once | 1.4 ms | 1.6 ms | 6.6 ms | 1.4 ms | 1.7 ms | 46 ms |
| Connections left open for 5 seconds | 1.3 ms | 1.5 ms | 8,400 ms | 1.5 ms | 3.0 ms | 13,300 ms |

Idle connections cost Muru, gunicorn and uvicorn next to nothing.
Granian limits how many connections a process holds, idle ones
included: with 4 processes the limit is 256 each unless
`--backpressure` raises it. Once its 1,024 places were taken by
connections doing nothing, new ones waited to be accepted until an idle
one closed, 1,500 to 2,400 of them at a time, and requests took
seconds. Behind a proxy this does not arise, as the proxy holds the
idle connections, not the server.

If a server limits connections, set the limit for the connections its
visitors leave open, not only for the requests in progress.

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

The three tables below repeat the measurements of the 14 byte handler
[above](#what-muru-costs-a-request), with nginx in front of each server
in each of the four arrangements. The first table gives the most
requests a second at peak, the second the mean response time back to
back, and the third the CPU used for each request at peak, nginx's
included. The first row of each is the server with nothing in front of
it, for comparison.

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

- **nginx adds a cost to every request, so it takes the largest share
  from the servers whose own cost is smallest.** uvicorn answered
  277,000 requests a second with nothing in front of it, 170,000 behind
  nginx over a Unix socket with connections kept open, and 61,000 over
  TCP with a connection for each request. Granian lost 30 to 65% of its
  peak, and gunicorn and Muru up to 30%.

- **Every request took 0.03 to 0.07 ms longer back to back** behind
  nginx, on every server.

- **A new connection for each request costs more than keeping a pool
  of connections open, and TCP costs more than a Unix socket.** For
  Muru WSGI over a Unix socket, keeping connections open took the peak
  from 46,900 to 58,900 requests a second, nearly the 59,300 it answered
  with nothing in front of it.

- **The gap at peak narrows.** uvicorn and Granian behind nginx answered
  1.1 to 3 times what Muru answered with nothing in front of it, where
  with nothing in front of any of them it was 4 to 5 times.

### Requests of uneven cost behind nginx

This is the measurement of [requests of uneven
cost](#requests-of-uneven-cost) above, 2 requests in 100 slow, sent as
the same visits at the same rates, with nginx in front of each server.
The table gives the 90th percentile, which is made of fast requests, so
it shows how long a fast request was held up behind a slow one. A fast
request takes about 1 ms:

```{image} images/performance/proxy-uneven-p90.svg
:alt: 90th percentile response time with 2 requests in 100 slow at 50 percent load, for each server with no proxy and behind nginx in four arrangements
:width: 100%
```

| 90th percentile, 2 in 100 slow | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| No proxy, 50% load | 1.3 ms | 1.6 ms | 6.4 ms | 1.4 ms | 1.8 ms | 51 ms |
| Unix socket, keepalive, 50% load | 1.3 ms | 1.3 ms | 14 ms | 1.5 ms | 7.0 ms | 36 ms |
| Unix socket, connection per request, 50% load | 1.4 ms | 1.3 ms | 585 ms | 1.5 ms | 1.2 ms | 596 ms |
| TCP, keepalive, 50% load | 1.4 ms | 2.4 ms | 4.9 ms | 1.5 ms | 7.1 ms | 9.7 ms |
| TCP, connection per request, 50% load | 1.4 ms | 1.4 ms | 6.4 ms | 1.6 ms | 1.9 ms | 56 ms |
| No proxy, 75% load | 6.4 ms | 21 ms | 11 ms | 14 ms | 13 ms | 120 ms |
| Unix socket, keepalive, 75% load | 6.4 ms | 27 ms | 117 ms | 19 ms | 54 ms | 88 ms |
| Unix socket, connection per request, 75% load | 8.4 ms | 5.4 ms | 548 ms | 17 ms | 15 ms | 509 ms |
| TCP, keepalive, 75% load | 6.4 ms | 44 ms | 7.1 ms | 16 ms | 60 ms | 63 ms |
| TCP, connection per request, 75% load | 2.5 ms | 16 ms | 18 ms | 24 ms | 16 ms | 119 ms |

What the table shows:

- **Behind nginx, a server sees nginx's connections, not the
  visitors'.** So what matters is whether nginx opens a connection for
  each request or keeps a pool of them open.

- **With a connection for each request, gunicorn and uvicorn behaved as
  they did with nothing in front of them.** Each request arrives on a
  new connection, and a process that is free accepts it.

- **With a pool of connections kept open, gunicorn and uvicorn held
  fast requests up more.** This is the effect of [connections kept
  open](#how-the-clients-connect-changes-the-result) again, with nginx
  as the client. nginx sends a request on any connection it has idle,
  whether or not the process at the other end is busy, and a request
  sent to a busy process waits there. uvicorn's 90th percentile at half
  load was 7 ms, against under 2 ms with a connection for each request,
  and at three quarters load it was 54 to 60 ms against 15 to 16 ms.

- **A pool of connections therefore costs these servers something as
  well as saving something.** It lowers the cost of each request, as
  the [hello world figures](#hello-world-behind-nginx) show, and it
  spreads requests less well when their costs differ.

- **Granian over a Unix socket with a connection for each request was
  slow at any load.** One of its four processes accepted nearly every
  connection, and in a separate run used 8.2 seconds of CPU where the
  others used 0.7 seconds each.

  The cause is how Granian listens on Linux. On TCP each of its
  processes opens its own listening socket on the port, and the kernel
  spreads new connections evenly across them. On a Unix socket the
  kernel cannot do that, so Granian opens one listening socket that all
  its processes share, and each new connection goes to whichever process
  accepts it first. A process already busy with requests is awake to
  accept, so it keeps taking new connections while the idle ones miss
  them, and it ends up with far more work than it can do. With nginx
  keeping a pool of connections open there are few new connections, and
  how they are shared matters less.

- **Muru's 90th percentile at half load was 1.3 to 1.6 ms in every
  arrangement,** as with nothing in front of it. Its edge puts the
  requests nginx sends into one queue and gives each to a worker with
  room for it, whichever connection it came on, so how nginx reaches
  the edge changes little.

- **At three quarters load the figures vary from one run to the
  next,** as they do with no proxy, so small differences between the
  arrangements there mean little.

### What TLS adds

A site is served over HTTPS, so something has to do the TLS work:
the server itself, or the proxy in front of it. These measurements were
made both ways. With no proxy, each server was given the certificate.
With nginx in front, nginx had the certificate and spoke plain HTTP to
the server over a Unix socket with connections kept open. The
certificate was self-signed, with an ECDSA P-256 key, a kind that
certificate authorities commonly issue.

TLS costs in two places: a handshake when a connection opens, and the
encryption of what is sent over it.

**Encryption costs little.** Over connections that stay open there is
one handshake and then only encryption. The table gives the most
requests a second for the 14 byte response over 64 such connections:

| Requests a second, peak, connections kept open | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| No proxy, no TLS | 59,300 | 23,900 | 246,000 | 55,400 | 277,100 | 223,800 |
| No proxy, TLS | 58,900 | 22,200 | 225,500 | 53,900 | 203,400 | 204,800 |
| Behind nginx, no TLS | 58,900 | 25,100 | 172,500 | 53,800 | 170,300 | 136,600 |
| Behind nginx, TLS | 57,900 | 26,300 | 144,100 | 53,300 | 152,400 | 121,300 |

Muru's peak moved by 3% or less. uvicorn's, with no proxy, fell by a
quarter, the largest change.

**Handshakes cost far more than the request.** Here every request came
on a connection of its own, so each TLS request carries a whole
handshake. The chart and table give the CPU the server used for each
request, nginx's included:

```{image} images/performance/tls-cpu.svg
:alt: CPU time for a 14 byte request on a connection of its own, for each server without and with TLS, with no proxy and behind nginx
:width: 100%
```

| CPU time for a request on its own connection | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| No proxy, no TLS | 0.08 ms | 0.19 ms | 0.04 ms | 0.11 ms | 0.04 ms | 0.04 ms |
| No proxy, TLS | 0.22 ms | 0.63 ms | 0.14 ms | 0.25 ms | 0.25 ms | 0.15 ms |
| Behind nginx, no TLS | 0.10 ms | 0.15 ms | 0.06 ms | 0.11 ms | 0.05 ms | 0.06 ms |
| Behind nginx, TLS | 0.28 ms | 0.32 ms | 0.24 ms | 0.32 ms | 0.24 ms | 0.25 ms |

- **A handshake cost Muru and Granian 0.10 to 0.14 ms of CPU, uvicorn
  0.21 ms and gunicorn 0.44 ms.** gunicorn sets up TLS afresh for each
  connection, loading the certificate and key again, and the others set
  it up once.

- **Behind nginx a handshake cost 0.16 to 0.21 ms whatever the server,**
  because nginx does the work.

**The peak in a deployed setup is nothing like the headline one.** Most
published benchmarks of small responses use no TLS, no proxy, and
connections that stay open for the whole run. The chart and table start
from that setup and end at two ways a site is really deployed: the
server doing its own TLS, and nginx doing it in front. From the second
row down, every request came on a new connection:

```{image} images/performance/tls-peak.svg
:alt: Peak requests a second for a 14 byte response for each server, from no TLS with connections kept open to TLS at the server and TLS at nginx with a new connection for each request
:width: 100%
```

| Requests a second, peak | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| No proxy, no TLS, connections kept open | 59,300 | 23,900 | 246,000 | 55,400 | 277,100 | 223,800 |
| No proxy, no TLS, new connections | 53,600 | 16,200 | 97,200* | 45,000 | 105,600* | 93,300* |
| Behind nginx, no TLS, new connections | 50,000 | 28,100 | 82,200* | 44,100 | 85,400* | 71,900* |
| No proxy, TLS at the server, new connections | 24,900 | 8,000 | 27,100* | 21,500 | 14,800* | 27,200* |
| Behind nginx, TLS at nginx, new connections | 19,200 | 17,600 | 21,800 | 17,100 | 23,400 | 21,200 |

\* The load generator held these back. It used nearly all of its 2 CPUs,
since it does its half of every connection and handshake, while the
server had more than one of its 6 CPUs to spare. The server could have
answered more.

- **The last row is the one to expect of a server behind a proxy.** It
  is how gunicorn and uvicorn are usually deployed, with the proxy doing
  the TLS. All six figures are between 17,000 and 24,000. In the first
  row Granian WSGI answered four times what Muru WSGI did, and uvicorn
  five times what Muru ASGI did. In the last row it is 1.1 and 1.4
  times.

- **Muru does not need the proxy, so the row above is the one to expect
  of it.** Its edge does the TLS itself, and it then answered 24,900
  requests a second under WSGI and 21,500 under ASGI. Under WSGI that is
  more than Granian (21,800) or gunicorn (17,600) answered behind nginx.
  Under ASGI it is about the same as Granian behind nginx (21,200), and
  less than uvicorn (23,400).

- **Granian can do its own TLS too.** It answered 9% more than Muru WSGI
  that way, and 27% more than Muru ASGI. Those two figures were held
  back by the load generator, so its lead is larger than they show. It
  used 0.14 and 0.15 ms of CPU for each request where Muru used 0.22 and
  0.25 ms.

- **Even the last two rows have a handler that does nothing.** One that
  takes a few milliseconds limits every server to far fewer requests
  than these.

A handshake for every request is the worst case. A visitor whose
connection carries several requests makes one handshake for all of them,
so a real site falls between the two kinds of row, and nearer the lower
ones the fewer requests each visitor makes.

**A returning visitor's handshake is shorter, if the server allows
it.** A browser keeps a ticket from its last connection to a site and
offers it on the next, and a server that accepts it skips the most
expensive part of the handshake. The client in these measurements did
the same. The table gives the share of visits whose connection resumed
an earlier session, at half load:

| | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| Sessions resumed, no proxy | 100% | none | 25% | 100% | 61% | 25% |
| Sessions resumed, behind nginx | 100% | 100% | 100% | 100% | 100% | 100% |

A ticket is good only where it can be read. Muru's edge is one process
and nginx's workers share their sessions, so any ticket they issued
works. Each Granian and uvicorn process can read only its own, so with 4
processes a visitor has to reach the same one again. gunicorn's are good
for nothing, since it sets TLS up afresh for each connection.

**With a handler that does some work, TLS is a small part of the
response.** The last table is the measurement of [requests of uneven
cost](#requests-of-uneven-cost) again, as visits of two requests, with
and without TLS. A visit's first request is timed from before it
connects, so the handshake is in the figures:

| 90th percentile, 2 in 100 slow | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| No proxy, no TLS, 50% load | 1.3 ms | 1.6 ms | 6.4 ms | 1.4 ms | 1.8 ms | 51 ms |
| No proxy, TLS, 50% load | 2.5 ms | 2.6 ms | 7.4 ms | 2.6 ms | 2.1 ms | 48 ms |
| Behind nginx, no TLS, 50% load | 1.3 ms | 1.3 ms | 14 ms | 1.5 ms | 7.0 ms | 36 ms |
| Behind nginx, TLS, 50% load | 3.4 ms | 7.8 ms | 7.7 ms | 5.7 ms | 12 ms | 49 ms |
| No proxy, no TLS, 75% load | 6.4 ms | 21 ms | 11 ms | 14 ms | 13 ms | 120 ms |
| No proxy, TLS, 75% load | 8.8 ms | 23 ms | 18 ms | 79 ms | 39 ms | 193 ms |
| Behind nginx, no TLS, 75% load | 6.4 ms | 27 ms | 117 ms | 19 ms | 54 ms | 88 ms |
| Behind nginx, TLS, 75% load | 10 ms | 36 ms | 12 ms | 52 ms | 68 ms | 96 ms |

- **At half load, TLS added about 1 ms to the 90th percentile with no
  proxy,** except on Granian ASGI, which waits far longer than that for
  other reasons. Behind nginx it added 2 to 7 ms on most servers.

- **At three quarters load TLS brings a server closer to its
  capacity.** The handshakes take CPU the handlers would have used, so
  requests wait longer. It shows most under ASGI, where Muru's 90th
  percentile went from 14 to 79 ms and uvicorn's from 13 to 39 ms. The
  three runs of Muru ASGI gave 27, 79 and 136 ms, so that figure is a
  rough one.

Leave room for TLS when you size a server: measure its capacity with TLS
on, and with clients that open new connections, as yours do.

### What this means for a comparison

A server measured with nothing in front of it is not the server as it
is deployed behind a proxy. The proxy's cost for each request lowers
the peak of the fastest servers most, and how the proxy reaches the
server changes how a slow request holds up the others, for better or
worse. Handshakes then cost more than the server itself does: [with a
new TLS connection for each request](#what-tls-adds), uvicorn behind
nginx answered 1.4 times what Muru did there, where in the usual
benchmark it answered five times as much. Measure a server in the setup it will be deployed in, with
the proxy if it will have one, with TLS, and with clients that connect
as yours do.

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

3. **Send requests the way your clients do.** Do not run the whole
   benchmark over connections the load generator keeps open, which is
   what most load generators do unless told otherwise. It favours
   servers such as Muru that choose a worker for each request, and
   counts against servers where a connection stays with the process that
   accepted it: gunicorn, uvicorn and Granian. It also leaves out the
   cost of opening connections, and of TLS handshakes. Use a tool that
   can open a connection, send a few requests and close it, at a steady
   rate of new connections. With a tool that cannot, run once with
   connections kept open and once with a new connection for each request
   (`--disable-keepalive` in `oha`), and expect your own traffic to fall
   between the two. [How the clients
   connect](#how-the-clients-connect-changes-the-result) shows how much
   it matters. Where the server's clients really do keep connections
   open for a long time, as a proxy with a pool of connections or
   another service does, measure it that way.

4. **Keep the load generator off the server's CPU.** Run it on another
   machine. Where that cannot be done, pin it to cores of its own and
   record how much CPU it used, and treat the result as a lower bound.

5. **Find the capacity, then measure below it.** Raise the request rate
   until the response time climbs without settling. Then run at 50% and
   75% of that rate, at a fixed rate and for several minutes, and record
   the median, the 95th and the 99th percentile.

6. **Run once through a deploy.** Deploy a new release in the middle of
   a run and count the failed requests and the longest response.

7. **Run once with uneven costs.** Add a path that takes a hundred
   times as long as the others to one request in a hundred, and watch
   the tail of the fast requests.

8. **Repeat each run.** The difference between two runs of the same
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
the load generators to the other 2, so the load generators took no CPU
from the servers. Each figure is the median of two or three runs of 10
to 20 seconds.

The servers ran on CPython 3.15.3 with the GIL: Muru, gunicorn 27.0.1,
uvicorn 0.56.0 with uvloop 0.24.0 and httptools 0.9.0, and Granian
2.8.10, with nginx 1.24.0 in front of them in [Behind a
proxy](#behind-a-proxy) alone. Muru ran under the daemon, `muructl
daemon run` with the application applied, with its access log and
compression off, and the other servers logged nothing for a request. It
was version 0.1.0a47 for the hello world figures over connections kept
open, and 0.1.0a48 for the rest.

Two load generators were used:

- **oha 1.16.0** sent the hello world requests, the requests that
  measured Muru's share of the response, and the comparison with
  connections kept open. It kept its connections open, except where a
  request is said to have a connection of its own. Those figures measure
  the cost of a request, or the most a server can do, and not how it
  treats real visitors.

- **A client written for these measurements** sent the visits. It opens
  connections at a steady rate, sends each one's requests one after
  another, and closes it. The first request of a visit is timed from
  when the visit was due, so its time includes connecting, the TLS
  handshake where there is one, and any wait for the server to accept
  the connection. Over TLS it resumes an earlier session when the server
  allows it, as a browser does.

The visits leave out a good deal of what a real site sees. They came
from the same machine, so there was no network delay and no slow
client. Every visit was of the same size, and they arrived evenly, not
in bursts.

Every request of every measurement in the tables was answered 200.

A virtual machine on one desktop computer is not a server in a data
centre. The figures compare the servers with each other on that
machine, and the differences between them are what to read, not the
absolute numbers. Waking a sleeping process costs more inside a virtual
machine than outside one, which weighs on Muru's idle and back to back
figures more than on the others'. The computer's cores are not all of
one speed either, and the virtual machine does not choose which it runs
on, so the same Python can take up to twice as long in one run as in
another. That is one reason to read small differences as none.

The application, the script that ran the measurements, the client that
sent the visits and the script that drew the charts are in the
`bench/pages` directory of Muru's source.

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
