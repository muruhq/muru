# Performance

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
  taken on [one computer of 8 cores](#where-the-figures-come-from). On
  another the figures differ, and so can their order.

- **Few applications come near these peaks.** A handler that works for 5 ms
  limits every server here to about the same rate.

- **Servers do different amounts of work for a request.** Some leave to a
  proxy what others do themselves, so the arrangement to compare is the
  one you would deploy.

[Load balancing](load-balancing.md), [WSGI vs ASGI](wsgi-and-asgi.md) and
[Free threading](free-threading.md) look in the same way at how requests are
shared among workers, at the two interfaces, and at Python without the GIL.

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

So the next two sections start with one worker, where the machine is less
in the way, and then add workers until it is.

## One worker

Each server was run with one worker process and sent requests for a 14 byte
response over 64 connections, each sending its next request as soon as the
last was answered. The server had 5 cores to use:

| One worker, 14 byte response | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| Requests a second, peak (higher is better) | 26,100 | 6,200 | 76,700 | 33,200 | 27,700 | 76,300 |
| Cores used, of 5 | 3.4 | 1.6 | 2.2 | 4.2 | 1.0 | 1.9 |
| CPU time for a request (lower is better) | 0.130 ms | 0.251 ms | 0.028 ms | 0.128 ms | 0.036 ms | 0.025 ms |

Neither more nor fewer cores used is better in itself. It says how much of
the machine the server took to give the figure above it.

- **One worker does not mean one core.** uvicorn does everything on one
  thread, so its worker used one core and could use no more. A Granian
  worker runs Python on one thread and its networking, in Rust, on others,
  and used about two.

- **One Muru worker comes with an edge.** Muru accepts connections in a
  process of its own, the edge, and that is most of why one worker used 3
  to 4 cores. Its 33,200 requests a second under ASGI are more than
  uvicorn's 27,700, and took four times the CPU.

- **CPU time for a request is the figure to compare.** It does not depend
  on how many cores a design can put to use. By that measure Muru costs
  about half of what gunicorn does, three and a half times what uvicorn
  does, and about 5 times what Granian does.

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
| 1 worker | 26,100 | 6,200 | 76,700 | 33,200 | 27,700 | 76,300 |
| 2 workers | 30,800 | 9,900 | 148,400 | 35,800 | 55,600 | 130,100 |
| 3 workers | 33,600 | 13,200 | 193,700 | 35,600 | 81,600 | 142,000 |
| 4 workers | 35,100 | 17,800 | 195,300 | 34,000 | 106,500 | 147,100 |
| 4 workers compared with 1 | 1.3 times | 2.9 times | 2.5 times | 1.0 times | 3.8 times | 1.9 times |

| Cores used at the peak, of 5 | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| 1 worker | 3.4 | 1.6 | 2.2 | 4.2 | 1.0 | 1.9 |
| 2 workers | 4.2 | 3.0 | 4.3 | 4.7 | 2.0 | 3.2 |
| 3 workers | 4.5 | 4.1 | 4.7 | 4.9 | 3.0 | 3.8 |
| 4 workers | 4.7 | 4.6 | 4.9 | 4.9 | 4.0 | 4.3 |

- **Muru ran into the machine first.** One ASGI worker and the edge already
  used 4.2 of the 5 cores, so three more workers had less than one core to
  share, and added nothing. Under WSGI the first worker left more over: the
  cores in use rose 1.4 times, and the requests 1.3 times with them.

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
| 3 cores | 20,100 | 19,100 | 120,600 | 19,500 | 79,900 | 69,000 |
| 4 cores | 27,200 | 25,000 | 144,800 | 26,900 | 106,700 | 91,900 |
| 5 cores | 33,900 | 18,300 | 189,600 | 33,900 | 105,500 | 142,100 |
| 6 cores | 39,000 | 17,800 | 170,300* | 40,200 | 104,700 | 155,200* |
| 6 cores compared with 3 | 1.9 times | 0.9 times | 1.4 times | 2.1 times | 1.3 times | 2.2 times |

\* The load generator held this back. With 6 cores for the server it had 2,
and used all of them.

- **Muru answered more with every core it was given.** From 3 cores to 6,
  twice as many, its 4 workers answered 1.9 times as many requests under
  WSGI and 2.1 times under ASGI. The workers were the same throughout, so
  it was the cores that had held it back.

- **uvicorn stopped at 4 cores,** one for each of its workers. It needs
  more workers to use more cores.

- **gunicorn did best with 4 cores, and lost a quarter with a fifth.** Each
  request cost it half as much CPU time again. The threads of a worker
  take turns with the GIL, and that probably costs more when they are
  spread over more cores. So its other peaks on this page, taken with 5 or
  6 cores, are not the best it can do.

- **Granian outran the load generator.** Its WSGI figure for 6 cores is
  lower than for 5, and says how fast the generator was, and not Granian.

More cores raise the point at which Muru stops, and leave the cost of a
request where it was. On 6 cores Muru answered about 7,000 requests a second
for each core it used, and uvicorn about 26,000.

### With a handler that does some work

A handler that computes for 5 ms keeps a core busy by itself. The same
servers, on the same 5 cores:

| 5 ms of Python, requests a second, peak (higher is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| 1 worker | 196 | 188 | 198 | 199 | 199 | 200 |
| 2 workers | 398 | 377 | 394 | 392 | 394 | 396 |
| 3 workers | 592 | 557 | 585 | 579 | 580 | 580 |
| 4 workers | 789 | 730 | 760 | 772 | 773 | 771 |
| 4 workers compared with 1 | 4.0 times | 3.9 times | 3.8 times | 3.9 times | 3.9 times | 3.9 times |

Every server got nearly 4 times as much from 4 workers. At about 200
requests a second for each worker, the server's own work is lost in the
handler's: Muru's edge used 0.12 of a core with 4 workers. The lower half of
the chart above shows the same thing from the other side: 4 workers that
compute fill 4 cores, and a fifth and sixth core add little until there are
workers to use them.

### On another machine, in another order

The same benchmark was run in a Linux virtual machine on a computer with an
Apple M4 processor, with the same versions of uvicorn and Granian. There
uvicorn answered 277,100 requests a second with 4 workers, and Granian ASGI
223,800. Here it is 107,100 and 148,400: both are lower, and they have
changed places.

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
| [Static files](../howto/static-files.md) and [compression](../howto/compression.md), without Python | the edge | the proxy, mostly |
| Virtual hosts, redirects and [rewrites](../howto/rewrite-rules.md) | the edge | the proxy |
| Giving each request to the worker with the fewest | the edge | nothing: the proxy sees one server, and [cannot choose among its processes](load-balancing.md#behind-nginx) |
| Holding requests in one queue until a worker is free | the edge | nothing: they wait in the process that has their connection |
| [Moving traffic between releases](../how-it-works/releases-and-traffic.md) that run side by side | the edge | the proxy, with other tools to drive it |
| Timing each phase of a request | the edge and the worker | split between the logs of two programs |

So a fair comparison puts a proxy in front of the servers that would have
one. [Behind a proxy](#behind-a-proxy) does that. It narrows the gap, and
with TLS and new connections it nearly closes it, but with connections kept
open the fastest servers stay well ahead.

### Where the CPU goes

The table splits the CPU time of a request at peak between the processes
that used it, with 4 workers. In the first two rows nothing was in front of
the server, and in the rest nginx was, over a Unix socket:

| CPU time for a request, peak (lower is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| No proxy: Muru's edge | 0.08 ms | none | none | 0.07 ms | none | none |
| No proxy: workers | 0.06 ms | 0.26 ms | 0.02 ms | 0.07 ms | 0.04 ms | 0.03 ms |
| Behind nginx: nginx | 0.04 ms | 0.05 ms | 0.03 ms | 0.04 ms | 0.03 ms | 0.03 ms |
| Behind nginx: Muru's edge | 0.07 ms | none | none | 0.06 ms | none | none |
| Behind nginx: workers | 0.06 ms | 0.25 ms | 0.03 ms | 0.07 ms | 0.03 ms | 0.03 ms |

- **Half or more of Muru's cost is its edge.** The edge used 0.07 to
  0.08 ms for a request. That is about twice what nginx used, for a proxy's
  work and more, such as choosing a worker and timing each request.

- **The rest is not explained by features.** A Muru worker used 0.06 to
  0.07 ms, a quarter of what a gunicorn worker did, and two to three times
  what a worker of Granian or uvicorn did. Taking requests from the edge
  and handing them to Python threads or an event loop has a cost of its
  own.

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
| Mean response time, back to back | 0.14 ms | 0.18 ms | 0.06 ms | 0.17 ms | 0.08 ms | 0.07 ms |
| Mean response time, idle | 0.54 ms | 0.56 ms | 0.40 ms | 0.64 ms | 0.35 ms | 0.47 ms |
| CPU time for a request, back to back | 0.15 ms | 0.20 ms | 0.05 ms | 0.19 ms | 0.07 ms | 0.06 ms |
| Muru's own phases, back to back | 0.05 ms | | | 0.06 ms | | |
| Muru's own phases, idle | 0.22 ms | | | 0.19 ms | | |

- **Back to back, a request on Muru takes about 0.1 ms longer than on
  Granian or uvicorn, and a little less than on gunicorn.** 0.05 to
  0.06 ms of it is Muru's own phases: routing at the edge, the crossing to
  the worker and back, and building the environ or scope.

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
| 300 a second | 0.32 ms | 0.50 ms | 0.25 ms | 0.50 ms | 0.24 ms | 0.33 ms |
| 1,000 a second | 0.22 ms | 0.31 ms | 0.12 ms | 0.25 ms | 0.11 ms | 0.15 ms |
| 3,000 a second | 0.18 ms | 0.27 ms | 0.07 ms | 0.23 ms | 0.09 ms | 0.07 ms |
| 10,000 a second | 0.15 ms | 0.32 ms | 0.06 ms | 0.19 ms | 0.06 ms | 0.06 ms |
| Peak | 0.14 ms | 0.26 ms | 0.02 ms | 0.15 ms | 0.04 ms | 0.03 ms |

| Mean response time (lower is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| 300 a second | 0.52 ms | 0.47 ms | 0.37 ms | 0.63 ms | 0.29 ms | 0.46 ms |
| 1,000 a second | 0.23 ms | 0.25 ms | 0.17 ms | 0.24 ms | 0.17 ms | 0.19 ms |
| 3,000 a second | 0.22 ms | 0.27 ms | 0.10 ms | 0.25 ms | 0.13 ms | 0.12 ms |
| 10,000 a second | 0.35 ms | 0.70 ms | 0.12 ms | 0.42 ms | 0.16 ms | 0.15 ms |

- **A request costs far more CPU at a low rate than at the peak,** on
  every server. At 300 a second it was twice as much on gunicorn, 2 to 3
  times on Muru, and 7 to 12 times on uvicorn and Granian.

- **So the servers are closer at an ordinary rate than their peaks
  suggest.** A Granian WSGI request used under a fifth of the CPU of a Muru
  one at peak, and four fifths of it at 300 a second.

- **Either way it is little CPU.** At 1,000 requests a second Muru used
  about a quarter of one core for its own work, and Granian and uvicorn
  about an eighth.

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
| Mean response time, back to back | 0.17 ms | 0.14 ms | 0.14 ms | 0.22 ms | 0.17 ms | 0.17 ms |
| Mean response time, idle | 0.49 ms | 0.57 ms | 0.54 ms | 0.52 ms | 0.63 ms | 0.64 ms |
| Requests a second, peak (higher is better) | 18,300 | 35,500 | 35,000 | 17,300 | 34,100 | 33,800 |
| CPU time for a request, peak | 0.26 ms | 0.13 ms | 0.14 ms | 0.28 ms | 0.14 ms | 0.15 ms |
| Muru's own time, empty handler at half of capacity | 0.28 ms | 0.25 ms | 0.25 ms | 0.30 ms | 0.30 ms | 0.30 ms |

`muructl serve` and the daemon measured alike. `muructl run` answered
about half as many requests a second at peak, and used about twice the CPU
for each: 0.26 against 0.14 ms under WSGI, and 0.28 against 0.15 ms under
ASGI. Both the edge and the workers used more CPU for a request, and
profiles of each under `muructl run` put the difference in the request's
record.

The record costs about a tenth of a millisecond a request, so it shows
only where the handler does almost nothing. With a handler that computes
for a millisecond or more, the three measured within a few hundredths of a
millisecond of each other. At 300 requests a second `muructl run` was even
the quickest of the three by a little, for a reason that has not been
found.

Never benchmark Muru under `muructl run`. A figure from it is the cost
of the development command's help, not of Muru as it serves an
application. Benchmark it under `muructl serve` or the daemon,
configured as it will be deployed.

## Behind a proxy

gunicorn's documentation strongly recommends running it behind a
proxy, and names nginx. uvicorn's recommends nginx in front of it for
resilience, over a Unix socket. Any server can also end up behind one: a
load balancer, a Kubernetes ingress, or an nginx that serves several sites
on one machine. A proxy reads each request and sends it on, so it adds its
own cost to every request, and it changes how requests reach the server's
worker processes.

The figures above have nothing in front of any server. These have nginx
in front of every server, Muru's edge included, arranged four ways:

| Arrangement | How nginx reaches the server |
| --- | --- |
| Unix socket, keepalive | over a Unix socket, keeping up to 64 connections open between requests (`keepalive 64`, with `proxy_http_version 1.1` and an empty `Connection` header) |
| Unix socket, connection per request | over a Unix socket, with a new connection for each request: nginx's default, and what the nginx examples in gunicorn's and uvicorn's documentation do |
| TCP, keepalive | over loopback TCP, keeping connections open as above |
| TCP, connection per request | over loopback TCP, with a new connection for each request |

nginx 1.28 ran 6 worker processes on the servers' cores, and its CPU is
counted with the server's. gunicorn listened with `--bind unix:PATH`,
uvicorn and Granian with `--uds PATH`, and Muru's daemon on a
[Unix socket listener](../howto/behind-a-proxy.md#a-proxy-on-a-unix-socket).

### Hello world behind nginx

The three tables below repeat the measurements of the 14 byte handler
above, with 4 workers and nginx in front of each server in each of the four
arrangements. The first table gives the most
requests a second at peak, the second the mean response time back to
back, and the third the CPU used for each request at peak, nginx's
included. The first row of each is the server with nothing in front of
it, for comparison.

The servers shared 6 cores with nginx here, and had 5 in the first row,
where the load generator needed the sixth. So a peak behind nginx is
flattered a little against one without it, and the CPU for each request is
the fairer comparison.

```{image} ../images/performance/proxy-peak.svg
:alt: Peak requests a second for a 14 byte response, for each server with no proxy and behind nginx in four arrangements
:width: 100%
```

| Requests a second, peak (higher is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| No proxy | 35,000 | 17,800 | 195,700 | 33,800 | 107,100 | 148,400 |
| Unix socket, keepalive | 34,000 | 18,000 | 105,400 | 35,800 | 102,900 | 87,400 |
| Unix socket, connection per request | 26,300 | 13,100 | 64,200 | 27,300 | 43,600 | 53,800 |
| TCP, keepalive | 30,200 | 16,000 | 90,200 | 31,700 | 68,300 | 77,600 |
| TCP, connection per request | 18,900 | 11,000 | 32,400 | 19,000 | 22,300 | 29,600 |

| Mean response time, back to back (lower is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| No proxy | 0.14 ms | 0.18 ms | 0.06 ms | 0.17 ms | 0.08 ms | 0.07 ms |
| Unix socket, keepalive | 0.17 ms | 0.19 ms | 0.09 ms | 0.20 ms | 0.09 ms | 0.10 ms |
| Unix socket, connection per request | 0.21 ms | 0.26 ms | 0.14 ms | 0.25 ms | 0.15 ms | 0.15 ms |
| TCP, keepalive | 0.19 ms | 0.23 ms | 0.11 ms | 0.23 ms | 0.13 ms | 0.12 ms |
| TCP, connection per request | 0.29 ms | 0.34 ms | 0.22 ms | 0.32 ms | 0.24 ms | 0.23 ms |

| CPU time for a request, peak (lower is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| No proxy | 0.14 ms | 0.26 ms | 0.02 ms | 0.15 ms | 0.04 ms | 0.03 ms |
| Unix socket, keepalive | 0.16 ms | 0.30 ms | 0.06 ms | 0.16 ms | 0.06 ms | 0.07 ms |
| Unix socket, connection per request | 0.21 ms | 0.41 ms | 0.09 ms | 0.21 ms | 0.13 ms | 0.11 ms |
| TCP, keepalive | 0.18 ms | 0.34 ms | 0.07 ms | 0.18 ms | 0.08 ms | 0.07 ms |
| TCP, connection per request | 0.30 ms | 0.50 ms | 0.18 ms | 0.31 ms | 0.25 ms | 0.20 ms |

What the tables show:

- **nginx adds a cost to every request, so it takes the largest share
  from the servers whose own cost is smallest.** Granian WSGI answered
  195,700 requests a second with nothing in front of it, 105,400 behind
  nginx over a Unix socket with connections kept open, and 32,400 over TCP
  with a connection for each request. Muru WSGI answered 35,000, 34,000
  and 18,900.

- **Keeping connections open to a Unix socket is the cheapest way to
  connect, and nginx's default the dearest.** With a pool of connections
  over a Unix socket, a request took 0.01 to 0.03 ms longer back to back
  than with no proxy. With a TCP connection opened for each it took about
  0.15 ms longer, on every server.

- **For Muru, a pool of connections is worth having.** Over a Unix socket
  it took the peak from 26,300 to 34,000 requests a second under WSGI.

- **The gap at peak narrows.** With a TCP connection for each request,
  Granian WSGI answered 1.7 times what Muru did, and uvicorn 1.2 times what
  Muru ASGI did. With nothing in front it was 5.6 and 3.2 times.

### Requests of uneven cost behind nginx

A proxy also changes which worker a request goes to. Behind nginx a server
sees nginx's connections and not the visitors'. A pool of them kept open
is cheaper for each request, and on gunicorn and uvicorn it holds fast
requests up more, because nginx sends a request on any idle connection
whether or not the process behind it is busy. Granian over a Unix socket
was slow at any load, and over TCP was not. Muru, whose edge chooses a
worker for each request, measured much the same in all four arrangements.

[Behind nginx](load-balancing.md#behind-nginx) has the figures and what to
do about them.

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

| Requests a second, peak, connections kept open (higher is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| No proxy, no TLS | 35,000 | 17,800 | 195,700 | 33,800 | 107,100 | 148,400 |
| No proxy, TLS | 33,000 | 15,900 | 177,300 | 31,300 | 75,400 | 136,400 |
| Behind nginx, no TLS | 34,000 | 18,000 | 105,400 | 35,800 | 102,900 | 87,400 |
| Behind nginx, TLS | 31,900 | 18,000 | 88,100 | 33,600 | 88,400 | 74,000 |

Muru's peak fell by 6 or 7%, and gunicorn's and Granian's by about a tenth.
uvicorn's, with no proxy, fell by 30%, the largest change.

**Handshakes cost far more than the request.** Here every request came
on a connection of its own, so each TLS request carries a whole
handshake. The chart and table give the CPU the server used for each
request, nginx's included:

```{image} ../images/performance/tls-cpu.svg
:alt: CPU time for a 14 byte request on a connection of its own, for each server without and with TLS, with no proxy and behind nginx
:width: 100%
```

| CPU time for a request on its own connection (lower is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| No proxy, no TLS | 0.18 ms | 0.37 ms | 0.09 ms | 0.20 ms | 0.15 ms | 0.09 ms |
| No proxy, TLS | 0.42 ms | 1.31 ms | 0.27 ms | 0.47 ms | 0.68 ms | 0.27 ms |
| Behind nginx, no TLS | 0.19 ms | 0.31 ms | 0.15 ms | 0.21 ms | 0.13 ms | 0.15 ms |
| Behind nginx, TLS | 0.67 ms | 0.79 ms | 0.60 ms | 0.71 ms | 0.58 ms | 0.61 ms |

- **A handshake cost Granian 0.18 ms of CPU, Muru 0.24 to 0.27 ms, uvicorn
  0.53 ms and gunicorn 0.94 ms.** gunicorn sets up TLS afresh for each
  connection, loading the certificate and key again, and the others set
  it up once.

- **Behind nginx a handshake cost 0.45 to 0.50 ms whatever the server,**
  because nginx does the work.

**The peak in a deployed setup is nothing like the headline one.** Most
published benchmarks of small responses use no TLS, no proxy, and
connections that stay open for the whole run. The chart and table start
from that setup and end at two ways a site is really deployed: the
server doing its own TLS, and nginx doing it in front. From the second
row down, every request came on a new connection:

```{image} ../images/performance/tls-peak.svg
:alt: Peak requests a second for a 14 byte response for each server, from no TLS with connections kept open to TLS at the server and TLS at nginx with a new connection for each request
:width: 100%
```

| Requests a second, peak (higher is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| No proxy, no TLS, connections kept open | 35,000 | 17,800 | 195,700 | 33,800 | 107,100 | 148,400 |
| No proxy, no TLS, new connections | 25,800 | 12,300 | 44,900* | 24,600 | 23,000 | 44,400* |
| Behind nginx, no TLS, new connections | 27,800 | 18,300 | 29,200* | 26,900 | 29,700* | 29,100* |
| No proxy, TLS at the server, new connections | 11,600 | 3,800 | 14,100* | 10,500 | 5,900 | 13,700* |
| Behind nginx, TLS at nginx, new connections | 8,100 | 7,600 | 8,200* | 8,000 | 8,300* | 8,200* |

\* The load generator held these back. It used nearly all of its CPUs,
since it does its half of every connection and handshake, while the
server had one or more of its own to spare. The server could have answered
more. The load generator had 3 cores for the rows with no proxy and 2 for
those behind nginx.

- **The last row is the one to expect of a server behind a proxy.** It is
  how gunicorn and uvicorn are usually deployed, with the proxy doing the
  TLS. All six figures are between 7,600 and 8,300. In the first row
  Granian WSGI answered over five times what Muru WSGI did.

- **Muru does not need the proxy, so the row above is the one to expect
  of it.** Its edge does the TLS itself, and it then answered 11,600
  requests a second under WSGI and 10,500 under ASGI. Behind nginx
  every server, Muru included, answered about 8,000.

- **Granian can do its own TLS too.** It answered about a fifth more than
  Muru WSGI that way, and a third more than Muru ASGI. Those two figures
  were held back by the load generator, so its lead is larger than they
  show. It used 0.27 ms of CPU for each request where Muru used 0.42 and
  0.47 ms.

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

| Share of visits, half load (higher is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| Sessions resumed, no proxy | 100% | none | 25% | 100% | 5% | 25% |
| Sessions resumed, behind nginx | 100% | 100% | 100% | 100% | 100% | 100% |

A ticket is good only where it can be read. Muru's edge is one process
and nginx's workers share their sessions, so any ticket they issued
works. Each Granian and uvicorn process can read only its own, so with 4
processes a visitor has to reach the same one again. The client offered
the ticket from the visit before, and with Granian one visit in four
reached the same process as the last. With uvicorn that process was
usually still busy with the last visit, so another took the next one and
few resumed. gunicorn's tickets are good for nothing, since it sets TLS up
afresh for each connection.

**With a handler that does some work, TLS is a small part of the
response.** The last table is the measurement of [requests of uneven
cost](load-balancing.md#requests-of-uneven-cost), as visits of two
requests, with and without TLS. A visit's first request is timed from
before it connects, so the handshake is in the figures:

| 90th percentile, 2 in 100 slow (lower is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| No proxy, no TLS, 50% load | 1.4 ms | 1.4 ms | 6.5 ms | 1.4 ms | 1.4 ms | 39 ms |
| No proxy, TLS, 50% load | 1.8 ms | 2.6 ms | 7.2 ms | 1.8 ms | 2.0 ms | 43 ms |
| Behind nginx, no TLS, 50% load | 1.4 ms | 6.3 ms | 48 ms | 1.5 ms | 4.3 ms | 163 ms |
| Behind nginx, TLS, 50% load | 1.9 ms | 3.7 ms | 50 ms | 2.0 ms | 6.7 ms | 162 ms |
| No proxy, no TLS, 75% load | 2.4 ms | 7.9 ms | 22 ms | 9.3 ms | 11 ms | 70 ms |
| No proxy, TLS, 75% load | 6.3 ms | 23 ms | 23 ms | 11 ms | 23 ms | 65 ms |
| Behind nginx, no TLS, 75% load | 4.4 ms | 39 ms | 480 ms | 7.6 ms | 52 ms | 446 ms |
| Behind nginx, TLS, 75% load | 6.5 ms | 30 ms | 519 ms | 9.4 ms | 54 ms | 435 ms |

- **At half load, TLS added about 0.4 ms with Muru.** It added 0.6 ms with
  uvicorn and 1.2 ms with gunicorn. That is the whole of what a visitor
  would notice of a handshake here, apart from the time on the network,
  which this machine does not have.

- **At 75% load, it added most where the worker does the TLS in Python's
  process.** gunicorn went from 7.9 to 23 ms and uvicorn from 11 to 23.
  The handshakes use CPU time that their workers needed for requests.
  Muru's edge does them in a process of its own, and Muru went from 2.4 to
  6.3 ms under WSGI and from 9.3 to 11 under ASGI.

- **Behind nginx, TLS changed little.** nginx does the handshakes, and how
  the requests were shared among the workers decided the rest, as it did
  without TLS.

Leave room for TLS when you size a server: measure its capacity with TLS
on, and with clients that open new connections, as yours do.

### What this means for a comparison

A server measured with nothing in front of it is not the server as it
is deployed behind a proxy. The proxy's cost for each request lowers
the peak of the fastest servers most, and how the proxy reaches the
server changes how a slow request holds up the others, for better or
worse. Handshakes then cost more than the server itself does: [with a new
TLS connection for each request](#what-tls-adds), every server behind nginx
answered about as many requests as any other, where in the usual benchmark
the fastest answered eleven times what the slowest did.

Measure a server in the setup it will be deployed in, with the proxy if it
will have one, with TLS, and with clients that connect as yours do.

## When that cost matters

A fixed cost matters in proportion to what it is added to. Added to a
handler that returns at once it is two fifths of the response time. Added
to a handler that takes a millisecond it is about 8%, to one that takes
5 ms about 2.5%, and to one that takes 20 ms under 1%.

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
| 0 ms | 0.25 ms | 39% | 0.30 ms | 40% |
| 1 ms | 0.10 ms | 8.0% | 0.11 ms | 7.8% |
| 5 ms | 0.14 ms | 2.5% | 0.12 ms | 2.3% |
| 20 ms | 0.17 ms | 0.8% | 0.15 ms | 0.7% |

Muru's own time is largest for the handler that does nothing because half
of that handler's capacity is about 17,000 requests a second, which keeps
the edge busy. It is also a little larger for the 5 and 20 ms handlers than
for the 1 ms one. They are sent fewer requests a second, so the edge and
the workers [sleep more often between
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
request that arrives while the slow ones are running depends on which
worker it is given to, and servers decide that differently. Muru's edge
gives each request to the worker with the fewest. On gunicorn, uvicorn and
Granian a request goes to the process that has its connection, even while
another process is free.

With 2 requests in 100 taking 50 ms longer than the rest, at three
quarters load, nine requests in ten were answered within 2.4 ms on Muru
WSGI, 7.9 ms on gunicorn and 22 ms on Granian WSGI. Under ASGI it was
9.3 ms on Muru, 11 ms on uvicorn and 70 ms on Granian. None of that shows
in a peak.

[Load balancing](load-balancing.md) has the measurements: where each server
sent its requests, and how long fast ones were held up.

### How the clients connect changes the result

Most load generators open their connections once and keep them for the
whole run. Real visitors bring a connection each, use it for a few
requests and leave it idle. Where a connection belongs to one worker
process, as on gunicorn, uvicorn and Granian, that changes the result: at
three quarters load gunicorn's 90th percentile was 7.9 ms with visitors who
come and go, and 85 ms over connections kept open.

**A benchmark over connections kept open therefore favors Muru,** which
chooses a worker for each request. [How clients
connect](load-balancing.md#how-clients-connect) measures it, along with
visits of different lengths and connections left idle.

### Overload

Past its capacity a server has to do something with the requests it
cannot serve. Look for whether they queue without limit, whether a
request that has waited too long is answered or left to hang, and
whether the server recovers as soon as the load falls.

Muru answers a request 503 when it has waited for a worker longer than
its [queue timeout](../howto/timeouts.md), and counts those answers in the
[metrics](../howto/metrics.md).

### Slow clients and large bodies

A benchmark's clients are on the same machine or the same network, and
read a response as fast as it is written. Real clients are slow, and a
worker that waits for one is a worker not serving another. Look for
what holds a worker while a request body arrives or a response drains.

Muru's edge reads the request head before a worker is involved, and
holds what it can of a response for the client.
[The client's part](../howto/metrics.md#the-clients-part) says how each
is measured.

### Deploying

A server is restarted for every release of the application. Run the
benchmark through a deploy and count the requests that failed or took
seconds.

In Muru a new release starts beside the running one and takes traffic
when it is ready, and the old one finishes the requests it has.
[Releases and traffic](../how-it-works/releases-and-traffic.md) describes
it.

### Crashes, memory and recycling

Workers crash, and grow in memory over days. Look for what happens to
the requests in a worker that dies, how a worker that has grown is
replaced, and whether capacity dips while it is.

The guides to [memory](../howto/memory.md) and
[recycling](../howto/recycling.md) say what Muru does.

### Seeing where the time went

When a request is slow, the first question is whether it waited or
worked, and where. Look for what the server reports for each request
besides its total time.

Muru times each request through its phases, in the
[metrics](../howto/metrics.md#where-a-requests-time-goes), the
[access log](../howto/logging.md) and the
[toolbar](../howto/toolbar.md), and gives each worker group a
[diagnosis](../howto/scaling.md#watching-and-overriding) of what holds it
back.

## What to look for

The measurements on these four pages found servers in trouble in a few
recurring ways. Each comes from how a server is built, and each can be
looked for in your own application:

| What you see | What can cause it | Where it shows | How to check |
| --- | --- | --- | --- |
| More workers do not raise the peak | the machine's CPU is full, or the load generator's is | [Muru and Granian here](#adding-workers), at a few workers | watch the CPU of the server and of the generator during the run |
| The peak falls by a third or more behind a proxy | the proxy costs more CPU than the server does | [Granian](#hello-world-behind-nginx) | measure with the proxy, over a Unix socket and with connections kept open |
| Fast requests are sometimes slow, with CPU to spare | they wait in a busy worker while another is free | servers [whose processes accept connections](load-balancing.md#where-the-requests-went) | send 2 slow requests in 100 and read the 90th percentile |
| It gets worse behind a proxy, or with connections kept open | the proxy's connections stay with some of the processes | [the same servers](load-balancing.md#behind-nginx) | compare visits that come and go with connections kept open |
| Every request on a worker stalls at once | a handler computes on the event loop | [ASGI servers](wsgi-and-asgi.md#asgi-with-handlers-that-compute) | look for requests that take as long as the slowest handler |
| Requests wait with the CPU idle | every thread, or every place on the loop, is taken by one that waits | [WSGI with few threads](wsgi-and-asgi.md#wsgi-with-requests-that-wait), and [ASGI with a low limit](wsgi-and-asgi.md#enough-places-for-the-requests-in-flight) | raise the threads or the concurrency and measure again |
| New connections are slow over HTTPS | full handshakes, or TLS done in the worker | [servers that do TLS in Python's process](#what-tls-adds) | measure with new connections, and count the sessions resumed |
| More threads do not help without the GIL | threads share a lock or the same objects | [free-threaded builds](free-threading.md#threads-that-share-objects) | compare 1, 2 and 4 threads in one process |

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
   what most load generators do unless told otherwise. It favors
   servers such as Muru that choose a worker for each request, and
   counts against servers where a connection stays with the process that
   accepted it: gunicorn, uvicorn and Granian. It also leaves out the
   cost of opening connections, and of TLS handshakes. Use a tool that
   can open a connection, send a few requests and close it, at a steady
   rate of new connections. With a tool that cannot, run once with
   connections kept open and once with a new connection for each request
   (`--disable-keepalive` in `oha`), and expect your own traffic to fall
   between the two. [How clients
   connect](load-balancing.md#how-clients-connect) shows how much
   it matters. Where the server's clients really do keep connections
   open for a long time, as a proxy with a pool of connections or
   another service does, measure it that way.

4. **Send some of the runs at random moments.** Real requests do not
   arrive at even intervals. Two that arrive together have to share a
   worker or go to two, and a steady rate never tests that. Even intervals
   vary less from run to run, so they are better for comparing two
   settings, and random ones for judging what visitors will see.

5. **Keep the load generator off the server's CPU.** Run it on another
   machine. Where that cannot be done, pin it to cores of its own.

6. **Check that the load generator kept up.** Record how much CPU it used,
   and whether it sent the rate it was asked for, on time. A generator
   short of CPU sends late, and unless it times each request from when it
   was due, the delay is lost or is counted as the server's. Treat a peak
   that used all of the generator's CPU as a lower bound.

7. **Find the capacity, then measure below it.** Raise the request rate
   until the response time climbs without settling. Then run at 50% and
   75% of that rate, at a fixed rate and for several minutes, and record
   the median, the 95th and the 99th percentile.

8. **Run once through a deploy.** Deploy a new release in the middle of
   a run and count the failed requests and the longest response.

9. **Run once with uneven costs.** Add a path that takes a hundred
   times as long as the others to one request in a hundred, and watch
   the tail of the fast requests.

10. **Repeat each run, and start the server again for some of them.** The
    difference between two runs of the same server is the smallest
    difference between two servers that means anything. Repeating a run
    without a restart is not enough: about one Python process in a hundred
    ran the same code much more slowly than the rest here, for as long as
    it lived. A server with such a worker looks slow in every run until it
    is restarted.

With Muru, read the request phases for each run as well as the totals.
`queue` rising says the workers were all busy, `gil` and `loop` say
requests waited inside a worker, and `handler` is the application's own
time. [Reading the phases](../howto/metrics.md#reading-the-phases) lists
what each means and what to change, and the
[scaling guide](../howto/scaling.md) covers the settings.

## Where the figures come from

Every figure on this page was measured on Linux (Ubuntu, kernel 7.0), on
a computer with an AMD Ryzen 7 5800H processor, which has 8 cores alike,
and not in a virtual machine. The processor's clock was held at 3.2 GHz, with
its boost turned off, so that a measurement did not depend on how warm the
computer was.

The servers, and nginx where it was in front of them, were kept to 6 of
the cores and the load generators to the other 2, so the load generators
took no CPU from the servers. The fastest servers can answer more small
responses than a load generator on 2 cores can ask for. So where the most
requests a second of the 14 byte response was measured with no proxy, the
servers had 5 cores and the load generator 3. In [The same workers with more
cores](#the-same-workers-with-more-cores) the servers had 3 to 6 and the
load generator 3, or 2 beside a server with 6. Each figure is the median of
two or three runs of 5 to 20 seconds.

The servers ran on CPython 3.15.3 with the GIL: Muru 0.1.0a50, gunicorn
27.0.1, uvicorn 0.56.0 with httptools 0.9.0, and Granian 2.8.10, with
uvloop 0.24.0 under every ASGI server. nginx 1.28.3 was in front of them in
[Behind a proxy](#behind-a-proxy) alone. Muru ran under the daemon,
`muructl daemon run` with the application applied, with its access log and
compression off, and the other servers logged nothing for a request.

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
client. Every visit was of the same size, and they arrived at even
intervals, except where a table says that they came at random moments.

Every request of every measurement in the tables was answered 200.

One such computer is not a server in a data center. The figures compare
the servers with each other on that machine, and the differences between
them are what to read, not the absolute numbers. Its processor is some
years old and was kept from its highest speed, so a newer server answers
more requests a second than any figure here.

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
