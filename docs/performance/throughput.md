# Throughput: what limits it, and what a request costs

Python web servers are often chosen from a chart of requests per second.
This page takes such a chart apart. It shows what the figure is made of,
what limits it as workers are added, and which parts of a server's design
cost CPU time and what they give in return.

It is not a ranking. The servers here, Muru, gunicorn, uvicorn and Granian,
are built in different ways, and each design meets its limits in a
different place. The measurements are there to show you those places, so
that you know what to look for with your own application. Three things to
keep in mind:

- **A peak belongs to the machine as much as to the server.** These were
  taken on [one computer of 8
  cores](benchmarking.md#where-the-figures-come-from). On another the
  figures differ, and so can their order.

- **Few applications come near these peaks.** A handler that works for 5 ms
  limits every server here to about the same rate.

- **Servers do different amounts of work for a request.** Some leave to a
  proxy what others do themselves, so the arrangement to compare is the
  one you would deploy.

[Performance](../performance.md) lists the other pages, which look in the
same way at proxies and TLS, at how requests are shared among workers, at
WSGI and ASGI, and at Python without the GIL.

## What a saturation test measures

The usual benchmark serves a handler that returns a few bytes, and
drives it as hard as the load generator can. The figure it reports is
the most requests a second the server completed.

With a handler that does nothing, that figure is the server's own cost for
a request: reading it, calling the application and writing the response.
It is also a measure of three things that are not the server:

- **The cores it was given.** The server is run until something is full. If
  that is the machine's CPU, then the result says how many cores there
  were, and adding workers cannot raise it.

- **The speed of those cores.** A server that does a request on one thread
  gains all that a faster core has to give. One that passes the request
  between threads or processes gains less, because it also waits for the
  system to wake them.

- **The load generator.** On the same machine it needs cores of its own,
  and a fast server can be held back by a slow generator.

It is a peak too, taken with every worker busy and requests waiting. A site
runs well below its capacity, where what its visitors see is how long a
request takes, and how long the slowest take.

So the sections after this start with one worker, where the machine is less
in the way, and then add workers until it is.

## One worker

Each server was run with one worker process and sent requests for a 14 byte
response over 64 connections, each sending its next request as soon as the
last was answered. The server had 5 cores to use:

| One worker, 14 byte response | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| Requests a second, peak (higher is better) | 32,200 | 6,200 | 76,300 | 56,800 | 27,600 | 75,800 |
| Cores used, of 5 | 3.2 | 1.6 | 2.1 | 3.8 | 1.0 | 1.9 |
| CPU time for a request (lower is better) | 0.100 ms | 0.250 ms | 0.028 ms | 0.067 ms | 0.036 ms | 0.025 ms |

Neither more nor fewer cores used is better in itself. It says how much of
the machine the server took to give the figure above it.

- **One worker does not mean one core.** uvicorn does everything on one
  thread, so its worker used one core and could use no more. A Granian
  worker runs Python on one thread and its networking, in Rust, on others,
  and used about two.

- **One Muru worker comes with an edge.** Muru accepts connections in a
  process of its own, the edge, and that is most of why one worker used 3 to 4
  cores. Its 56,800 requests a second under ASGI are twice uvicorn's 27,600,
  and took nearly four times the CPU.

- **CPU time for a request is the figure to compare.** It does not depend on
  how many cores a design can put to use. By that measure Muru costs two
  fifths of what gunicorn does under WSGI, twice what uvicorn does under ASGI,
  and about 3 times what Granian does under either.

[What Muru costs a request](#what-muru-costs-a-request) says where that CPU
time goes and what it pays for.

How each server was run, here and in the rest of the page:

| Server | Configuration |
| --- | --- |
| Muru WSGI | the daemon, 4 threads in each worker process |
| Muru ASGI | the daemon, one event loop in each worker process, on uvloop |
| gunicorn | the `gthread` worker class, 4 threads in each process |
| Granian WSGI | `--blocking-threads 4` |
| uvicorn | uvloop and httptools |
| Granian ASGI | uvloop |

Every ASGI server was told to use uvloop, so that they are compared alike.
Muru runs on asyncio unless told otherwise. [Asyncio or
uvloop](wsgi-and-asgi.md#asyncio-or-uvloop) says how to choose, and how much
it changes.

## Adding workers

A second worker can only help if there is CPU left for it to use. The chart
shows the cores each server used at its peak with 1 to 4 workers, against
the 5 there were, and what that did to the requests it answered:

```{image} ../images/performance/workers-cores.svg
:alt: Cores used of the 5 available, and requests a second compared with one worker, for six servers with 1, 2, 3 and 4 worker processes answering a 14 byte response
:width: 100%
```

| A 14 byte response, requests a second, peak (higher is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| 1 worker | 32,200 | 6,200 | 76,300 | 56,800 | 27,600 | 75,800 |
| 2 workers | 39,000 | 10,000 | 149,400 | 60,200 | 55,800 | 131,300 |
| 3 workers | 43,100 | 13,300 | 194,400 | 60,200 | 81,900 | 143,200 |
| 4 workers | 45,300 | 17,700 | 193,700 | 58,500 | 108,000 | 144,800 |
| 4 workers compared with 1 | 1.4 times | 2.8 times | 2.5 times | 1.0 times | 3.9 times | 1.9 times |

| Cores used at the peak, of 5 | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| 1 worker | 3.2 | 1.6 | 2.1 | 3.8 | 1.0 | 1.9 |
| 2 workers | 4.0 | 3.0 | 4.3 | 4.3 | 2.0 | 3.3 |
| 3 workers | 4.4 | 4.1 | 4.7 | 4.5 | 3.0 | 3.9 |
| 4 workers | 4.5 | 4.6 | 4.9 | 4.6 | 4.0 | 4.3 |

- **Muru ran into the machine first.** One ASGI worker and the edge already
  used 3.8 of the 5 cores, so three more workers had little more than one core
  to share, and added hardly anything. Under WSGI the first worker left more
  over: the cores in use rose 1.4 times, and the requests 1.4 times with them.

- **Granian ran into it as well.** Under WSGI it used 4.7 cores with 3
  workers, and a fourth added almost nothing. It answers far more requests
  with each core, so it meets the same limit at a higher figure.

- **uvicorn never did.** Each worker is one busy thread, so 4 of them used
  4 cores and answered nearly 4 times as many requests. It scaled best
  because one worker uses the least of the machine.

**So a chart of 4 workers on a small machine shows the machine.** It says
little about what a server would do with a fifth worker or a sixteenth core.

### The same workers with more cores

To take the workers out of the question, each server was then kept at 4 of
them and given 3, 4, 5 and 6 cores. A bar shows how a server grew from what
it did on 3 cores, and its label the requests a second it answered:

```{image} ../images/performance/cores-peak.svg
:alt: Peak requests a second from 4 workers on 3, 4, 5 and 6 cores compared with 3 cores, for six servers, for a 14 byte response and for a handler that computes for 5 ms
:width: 100%
```

| A 14 byte response, 4 workers, requests a second, peak (higher is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| 3 cores | 29,000 | 19,700 | 124,200 | 35,800 | 79,900 | 69,400 |
| 4 cores | 38,800 | 25,300 | 140,400 | 48,900 | 107,200 | 94,300 |
| 5 cores | 45,500 | 17,600 | 194,400 | 58,600 | 107,700 | 146,600 |
| 6 cores | 50,700 | 17,800 | 170,100* | 65,000 | 106,700 | 159,100* |
| 6 cores compared with 3 | 1.7 times | 0.9 times | 1.4 times | 1.8 times | 1.3 times | 2.3 times |

\* The load generator held this back. With 6 cores for the server it had 2,
and used all of them.

- **Muru answered more with every core it was given.** From 3 cores to 6,
  twice as many, its 4 workers answered 1.7 times as many requests under WSGI
  and 1.8 times under ASGI. The workers were the same throughout, so it was
  the cores that had held it back.

- **uvicorn stopped at 4 cores,** one for each of its workers. It needs
  more workers to use more cores.

- **gunicorn did best with 4 cores, and lost nearly a third with a fifth.**
  Each request cost it over half as much CPU time again. The threads of a
  worker take turns with the GIL, and that probably costs more when they are
  spread over more cores. So its other peaks on this page, taken with 5 or 6
  cores, are not the best it can do.

- **Granian outran the load generator.** Its WSGI figure for 6 cores is
  lower than for 5, and says how fast the generator was, and not Granian.

More cores raise the point at which Muru stops, and leave the cost of a
request where it was. On 6 cores Muru answered about 10,000 requests a second
for each core it used under WSGI and 12,000 under ASGI, and uvicorn about
27,000.

### With a handler that does some work

A handler that computes for 5 ms keeps a core busy by itself. The same
servers, on the same 5 cores:

| 5 ms of Python, requests a second, peak (higher is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| 1 worker | 196 | 189 | 199 | 199 | 194 | 201 |
| 2 workers | 395 | 376 | 393 | 392 | 392 | 395 |
| 3 workers | 590 | 548 | 587 | 586 | 583 | 590 |
| 4 workers | 788 | 729 | 773 | 775 | 770 | 780 |
| 4 workers compared with 1 | 4.0 times | 3.9 times | 3.9 times | 3.9 times | 4.0 times | 3.9 times |

Every server got nearly 4 times as much from 4 workers. At about 200 requests
a second for each worker, the server's own work is lost in the handler's:
Muru's edge used 0.09 of a core with 4 workers. The lower half of the chart
above shows the same thing from the other side: 4 workers that compute fill 4
cores, and a fifth and sixth core add little until there are workers to use
them.

### On another machine, in another order

The same benchmark was run in a Linux virtual machine on a computer with an
Apple M4 processor, with the same versions of uvicorn and Granian. There
uvicorn answered 277,100 requests a second with 4 workers, and Granian ASGI
223,800. Here it is 108,100 and 147,200: both are lower, and they have changed
places.

uvicorn does all its work on one thread, so it is likely to gain the most
from a faster core, though that has not been confirmed. Whatever the cause,
a difference of that size between two servers can turn around on another
machine.

## What Muru costs a request

A request to Muru goes through two processes. The edge accepts the
connection, reads the request and chooses a worker, and sends the
request to it over a Unix socket. The worker calls the application and
sends the response back the same way.
[The worker protocol](../how-it-works/worker-protocol.md#what-the-hop-costs)
describes the hop.

### What the second process is for

A server whose worker processes accept connections themselves has one
process on that path where Muru has two. In production such a server often
has a second one all the same, a proxy such as nginx. gunicorn's
documentation strongly recommends one, and uvicorn's recommends nginx for
resilience. The edge does much of that work inside Muru:

| Work | With Muru | With a server and a proxy |
| --- | --- | --- |
| Holding clients' connections, slow ones included, away from the workers | the edge | the proxy |
| TLS | the edge | the proxy, or the server where it can |
| [Static files](../howto/static-files.md), without Python | the edge | the proxy, or Granian itself |
| [Compression](../howto/compression.md), without Python | the edge | the proxy |
| Virtual hosts, redirects and [rewrites](../howto/rewrite-rules.md) | the edge | the proxy |
| Giving each request to the worker with the fewest | the edge | nothing: the proxy sees one server, and [cannot choose among its processes](load-balancing.md#behind-nginx) |
| Holding requests in one queue until a worker is free | the edge | nothing: they wait in the process that has their connection |
| [Moving traffic between releases](../how-it-works/releases-and-traffic.md) that run side by side | the edge | the proxy, with other tools to drive it |
| Timing each phase of a request | the edge and the worker | split between the logs of two programs |

So a fair comparison puts a proxy in front of the servers that would have one.
[As each server would be
deployed](proxies-and-tls.md#as-each-server-would-be-deployed) does that, over
HTTPS. With nothing in front, uvicorn answered nearly twice as many requests
as Muru. With nginx connecting to it for each request it answered three fifths
as many, and with a pool of connections a third more. Granian, which needs no
proxy, stayed further ahead.

### Where the CPU goes

The table splits the CPU time of a request at peak between the processes
that used it, with 4 workers. In the first two rows nothing was in front of
the server, and in the rest nginx was, over a Unix socket:

| CPU time for a request, peak (lower is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| No proxy: Muru's edge | 0.05 ms | none | none | 0.04 ms | none | none |
| No proxy: workers | 0.05 ms | 0.26 ms | 0.03 ms | 0.04 ms | 0.04 ms | 0.03 ms |
| Behind nginx: nginx | 0.04 ms | 0.05 ms | 0.03 ms | 0.03 ms | 0.03 ms | 0.03 ms |
| Behind nginx: Muru's edge | 0.04 ms | none | none | 0.04 ms | none | none |
| Behind nginx: workers | 0.05 ms | 0.25 ms | 0.03 ms | 0.04 ms | 0.03 ms | 0.03 ms |

- **Half of Muru's cost is its edge.** The edge used 0.04 to 0.05 ms for a
  request. That is a little more than nginx used, for a proxy's work and more,
  such as choosing a worker and timing each request.

- **The rest is what a worker costs.** Under WSGI a Muru worker used 0.05 ms,
  a fifth of what a gunicorn worker did and twice what Granian's did. Under
  ASGI it used 0.04 ms, about as much as uvicorn's and a little more than
  Granian's, though theirs also hold the clients' connections. Taking requests
  from the edge and handing them to Python threads or an event loop has a cost
  of its own.

- **Muru does not need a proxy in front of it,** and then the edge is the
  only such cost.

### How long a request takes

Most requests do not arrive at a server's peak. The table gives the
14 byte response at the other end, on servers of 4 workers with little to
do:

- **Back to back:** one client connection sends a request, waits for
  the answer, and sends the next at once. This is the time one request
  takes when the server is awake and has nothing else to do.

- **Idle:** 300 requests a second over 8 connections. At that rate the
  server's processes go to sleep between requests, so every request
  finds them asleep and has to wake them.

The last two rows are, for Muru alone, how much of the response time was
Muru's own phases: its time on the request apart from the application and
from waiting.

| 14 byte response, 4 workers (lower is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| Mean response time, back to back | 0.12 ms | 0.19 ms | 0.06 ms | 0.14 ms | 0.08 ms | 0.07 ms |
| Mean response time, idle | 0.53 ms | 0.54 ms | 0.39 ms | 0.61 ms | 0.34 ms | 0.48 ms |
| CPU time for a request, back to back | 0.11 ms | 0.20 ms | 0.05 ms | 0.14 ms | 0.07 ms | 0.06 ms |
| Muru's own phases, back to back | 0.05 ms | | | 0.05 ms | | |
| Muru's own phases, idle | 0.23 ms | | | 0.21 ms | | |

- **Back to back, a request on Muru takes 0.06 to 0.07 ms longer than on
  Granian or uvicorn, and less than on gunicorn.** 0.05 ms of it is Muru's own
  phases: routing at the edge, the crossing to the worker and back, and
  building the environ or scope.

- **Idle, a request on Muru takes 0.1 to 0.3 ms longer than on Granian or
  uvicorn, and about as long as on gunicorn.** Some 0.2 ms of it is Muru's
  own phases, most of it the time to wake the edge and the worker from
  sleep as the request passes through each.

Muru reports this cost for every request it serves. The `edge`,
`transit`, `prepare` and `return` phases of
[`muru_request_phase_seconds`](../howto/metrics.md#where-a-requests-time-goes)
are Muru's own time, apart from the waits and from the application.

### What a request costs as the load grows

A peak is the cheapest a request ever gets. A server that is busy all the
time never goes to sleep, and handles several requests each time it looks
for more. At an ordinary rate its processes sleep between requests, and
waking them costs CPU as well as time.

The same 14 byte response was requested 300, 1,000, 3,000 and 10,000
times a second, over 64 connections:

```{image} ../images/performance/rates-cpu.svg
:alt: CPU time for a 14 byte response at 300, 1,000, 3,000 and 10,000 requests a second and at peak, for each server
:width: 100%
```

| CPU time for a request (lower is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| 300 a second | 0.42 ms | 0.50 ms | 0.25 ms | 0.50 ms | 0.26 ms | 0.33 ms |
| 1,000 a second | 0.19 ms | 0.31 ms | 0.12 ms | 0.20 ms | 0.11 ms | 0.15 ms |
| 3,000 a second | 0.14 ms | 0.27 ms | 0.07 ms | 0.18 ms | 0.08 ms | 0.07 ms |
| 10,000 a second | 0.12 ms | 0.32 ms | 0.07 ms | 0.12 ms | 0.06 ms | 0.06 ms |
| Peak | 0.10 ms | 0.26 ms | 0.03 ms | 0.08 ms | 0.04 ms | 0.03 ms |

| Mean response time (lower is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| 300 a second | 0.54 ms | 0.51 ms | 0.37 ms | 0.61 ms | 0.31 ms | 0.46 ms |
| 1,000 a second | 0.22 ms | 0.26 ms | 0.18 ms | 0.21 ms | 0.17 ms | 0.20 ms |
| 3,000 a second | 0.17 ms | 0.27 ms | 0.10 ms | 0.21 ms | 0.12 ms | 0.12 ms |
| 10,000 a second | 0.28 ms | 0.69 ms | 0.12 ms | 0.32 ms | 0.16 ms | 0.15 ms |

- **A request costs far more CPU at a low rate than at the peak,** on every
  server. At 300 a second it was twice as much on gunicorn, 4 to 6 times on
  Muru, and 7 to 12 times on uvicorn and Granian.

- **So the servers are closer at an ordinary rate than their peaks suggest.**
  A Granian WSGI request used a quarter of the CPU of a Muru one at peak, and
  three fifths of it at 300 a second.

- **Either way it is little CPU.** At 1,000 requests a second Muru used about
  a fifth of one core for its own work, and Granian and uvicorn about an
  eighth.

To work out what a server costs at your own rate, measure it at that rate.
The cost at the peak promises too much.

### Measure Muru as it is deployed

`muructl run` is the development command, and it is made for
development alone. It does a good deal of work to help while an
application is written: it reloads the application when its code
changes, puts the [toolbar](../howto/toolbar.md) into HTML pages, writes
each request to the terminal, and can trace requests and report what
each load of the application imports. Each of these can be turned off.

One cannot. A development run keeps a record of every request it serves,
which is what the [dashboard's](../howto/dashboard.md) request pages, the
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

| 14 byte response (lower is better, except as said) | WSGI, `run` | WSGI, `serve` | WSGI, daemon | ASGI, `run` | ASGI, `serve` | ASGI, daemon |
| --- | --- | --- | --- | --- | --- | --- |
| Mean response time, back to back | 0.14 ms | 0.12 ms | 0.12 ms | 0.17 ms | 0.14 ms | 0.14 ms |
| Mean response time, idle | 0.53 ms | 0.54 ms | 0.53 ms | 0.57 ms | 0.62 ms | 0.61 ms |
| Requests a second, peak (higher is better) | 23,000 | 46,700 | 45,600 | 25,300 | 60,300 | 58,600 |
| CPU time for a request, peak | 0.21 ms | 0.10 ms | 0.10 ms | 0.19 ms | 0.08 ms | 0.08 ms |
| Muru's own time, empty handler at half of capacity | 0.26 ms | 0.21 ms | 0.21 ms | 0.31 ms | 0.29 ms | 0.30 ms |

`muructl serve` and the daemon measured alike. `muructl run` answered half as
many requests a second at peak or fewer, and used at least twice the CPU for
each: 0.21 against 0.10 ms under WSGI, and 0.19 against 0.08 ms under ASGI.
Both the edge and the workers used more CPU for a request, and profiles of
each under `muructl run` put the difference in the request's record.

The record costs about a tenth of a millisecond a request, so it shows only
where the handler does almost nothing. With a handler that computes for a
millisecond or more, the three measured within a few hundredths of a
millisecond of each other. At 300 requests a second `muructl run` was even the
quickest of the three by a little under ASGI, for a reason that has not been
found.

Never benchmark Muru under `muructl run`. A figure from it is the cost
of the development command's help, not of Muru as it serves an
application. Benchmark it under `muructl serve` or the daemon,
configured as it will be deployed.

## When that cost matters

A fixed cost matters in proportion to what it is added to. Added to a handler
that returns at once it is a third to a half of the response time. Added to a
handler that takes a millisecond it is about 7%, to one that takes 5 ms about
2.5%, and to one that takes 20 ms under 1%.

```{image} ../images/performance/muru-share.svg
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

| Handler CPU (lower is better in every column) | Muru's own time, WSGI | Share of the response, WSGI | Muru's own time, ASGI | Share of the response, ASGI |
| --- | --- | --- | --- | --- |
| 0 ms | 0.21 ms | 34% | 0.30 ms | 46% |
| 1 ms | 0.09 ms | 6.8% | 0.09 ms | 6.6% |
| 5 ms | 0.14 ms | 2.6% | 0.12 ms | 2.2% |
| 20 ms | 0.17 ms | 0.8% | 0.15 ms | 0.7% |

Muru's own time is largest for the handler that does nothing because half of
that handler's capacity is 22,000 to 24,000 requests a second, which keeps the
edge busy. It is also a little larger for the 5 and 20 ms handlers than for
the 1 ms one. They are sent fewer requests a second, so the edge and the
workers [sleep more often between
them](#what-a-request-costs-as-the-load-grows).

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
