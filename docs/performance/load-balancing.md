# Workers and load balancing

A Python server runs an application in several worker processes, and
something has to decide which of them takes each request. That decision is
easy to overlook, because it hardly matters while every request costs the
same. When some requests are slow, it decides how many fast ones wait
behind them.

This page is about where that goes wrong. It says who makes the decision in
Muru, gunicorn, uvicorn and Granian, and measures where the requests went,
how long they waited, and how clients and a proxy change that.

It is not a ranking. Each way of choosing a worker does well with some
traffic and badly with other traffic, and the measurements are there to
show you which is which, so that you can tell which kind you have.

These figures depend less on the machine than a
[peak](throughput.md#adding-workers) does. Each server had 4 worker processes
and 6 cores, and was sent at most three quarters of what the slowest server of
its kind could answer. No server used more than 3.4 of the 6 cores at those
rates, so a request that waited was waiting for a busy worker, and not for a
core.

## The difference in brief

| Server | What chooses the worker | When | What it goes by |
| --- | --- | --- | --- |
| Muru | the edge, one process in front of the workers | for each request | how many requests each worker has in progress |
| gunicorn, uvicorn | the worker processes, which all wait on one listening socket | for each connection | which process accepts it first |
| Granian, on a TCP port | the kernel, which spreads new connections over a listening socket for each process | for each connection | nothing: every process gets an even share |
| Granian, on a Unix socket | the worker processes, which share one listening socket | for each connection | which process accepts it first |

Two differences follow from the table:

- **Muru holds waiting requests in one queue.** A request that finds every
  worker full waits at the edge, and goes to whichever worker has a place
  first. On the other servers a request waits in the process that holds
  its connection, even while another process is free.

- **Muru chooses for each request, the others for each connection.** Every
  request on a connection goes to the process that accepted it. A client
  that keeps its connection open keeps its process too.

### Where each way meets its limit

| How the worker is chosen | What it does well | Where it runs into trouble |
| --- | --- | --- |
| One queue in front of the workers: Muru | shares requests by how many each worker has, whatever the connections do | every request [costs a second process some CPU](throughput.md#what-muru-costs-a-request), and the count does not say that one of a worker's requests is a slow one |
| One listening socket that the processes share: gunicorn, uvicorn | a process that is busy computing leaves new connections to the others | a process whose requests wait goes on accepting, and [connections kept open](#connections-kept-open) stay where they are |
| A listening socket for each process: Granian over TCP | every process gets the same number of connections | a connection goes to a process [whether or not it is busy](#where-the-requests-went) |
| One socket shared by processes that hold many connections: Granian over a Unix socket | it is the cheapest way to [connect a proxy](proxies-and-tls.md) | the process already at work [takes most of the connections](#where-the-requests-went-behind-nginx) |

The rest of the page measures these one at a time.

## Where the requests went

To see how well each server shares requests out, the test application says
in each response which process served it, and when. From that, the number
of requests in progress in each worker is known at the moment each request
was sent. A request went to a **busier worker** when another worker had
fewer requests in progress.

Every server had 4 worker processes, and 4 threads in each for WSGI.
Requests arrived at random moments, as real ones do, and 2 in 100 of them
were slow. Two handlers were measured:

- **Computing:** a request computes in Python for 1 ms, and a slow one for
  51 ms.

- **Waiting:** a request takes 30 ms, of which it computes for 3 ms and
  waits for the rest, as a view that queries a database does. A slow one
  takes 500 ms and computes for 50 ms of them.

```{image} ../images/performance/sharing.svg
:alt: Share of requests given to a worker when another had fewer in progress, for six servers with nothing in front and behind nginx, for a handler that computes and one that waits, at 50 and 75 percent load
:width: 100%
```

With nothing in front of the servers:

| Given to a busier worker (lower is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| Computing, 50% load | 0.4% | 7.9% | 41% | 0.5% | 8.1% | 47% |
| Computing, 75% load | 1.1% | 25% | 58% | 1.3% | 30% | 64% |
| Waiting, 50% load | 0.4% | 73% | 64% | 0.4% | 75% | 63% |
| Waiting, 75% load | 0.4% | 78% | 70% | 0.4% | 71% | 66% |

For comparison, this is how many would have gone to a busier worker if
each request had gone to a worker picked at random. It is a baseline to read
the table above against, and differs between servers because it depends on
how evenly loaded the workers already were:

| Expected by chance | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| Computing, 50% load | 37% | 38% | 42% | 41% | 38% | 46% |
| Computing, 75% load | 47% | 51% | 58% | 51% | 50% | 64% |
| Waiting, 50% load | 50% | 65% | 63% | 50% | 64% | 63% |
| Waiting, 75% load | 53% | 69% | 69% | 53% | 67% | 66% |

- **Muru gave a request to a busier worker about 1 time in 100, or less.** The
  edge knows how many requests each worker has, and gives a new one to the
  worker with the fewest.

- **gunicorn and uvicorn did well at half load when requests compute.** A
  process that is busy computing is slow to accept, so a new connection
  usually goes to a process that is free. At three quarters load the
  effect was weaker.

- **When requests mostly wait, gunicorn and uvicorn did worse than
  chance.** A process whose requests are waiting is as quick to accept as
  an idle one, however many it has, and Linux tends to wake the same
  process each time. One process was given about 4 in 10 of all requests
  at half load, where an even share is a quarter.

- **Granian on a TCP port did as well as chance, and no better.** Every
  process got an even share of the requests, a quarter each. An even share
  is not the same as sending each request to the process with the least to
  do.

### What it did to response times

The table gives p90, the 90th percentile of the response time, for the quick
requests alone: 9 in 10 of them were answered within this time. With nothing
in its way, a quick request that computes takes about 1.3 ms, and one that
waits about 31 ms:

| p90 of the quick requests (lower is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| Computing, 50% load | 1.6 ms | 2.7 ms | 6.4 ms | 2.1 ms | 1.5 ms | 34 ms |
| Computing, 75% load | 6.3 ms | 13 ms | 15 ms | 8.9 ms | 13 ms | 76 ms |
| Waiting, 50% load | 32 ms | 72 ms | 44 ms | 32 ms | 33 ms | 34 ms |
| Waiting, 75% load | 52 ms | 1,424 ms | 124 ms | 34 ms | 35 ms | 39 ms |

- **Badly shared requests cost most when they compute.** On Granian ASGI, a
  quick request that landed behind a slow one waited for all of it, since
  an event loop runs one thing at a time.

- **For requests that wait, sharing mattered little under ASGI.** An event
  loop holds many waiting requests at once, so a worker with more of them is
  not much slower. On all three ASGI servers p90 was within 40 ms.

- **It mattered a great deal under WSGI, where each worker has 4 threads.** A
  worker given more requests than it has threads makes the rest wait, while
  other workers have threads free. gunicorn's p90 at three quarters load was
  over 1.4 seconds. Muru's was 52 ms, because at that load all 16 threads were
  sometimes busy at once.

## Requests of uneven cost

The measurement above sends requests at random moments, which is closest
to real traffic. The measurements from here on send them at even
intervals, so that two servers, or two arrangements of one, can be
compared with less left to chance.

Two kinds of traffic were sent:

- **Even costs:** every request computes in Python for 1 ms.
- **2 in 100 slow:** the same, except that 2 requests in 100, chosen at
  random, compute for 50 ms more.

The requests were sent as **visits**. A visit is one connection that
sends two requests, the second when the first is answered, and then
closes. New visits arrived at a steady rate, whether or not the earlier
ones had finished. This stands for people using a site: each opens a
page, the browser asks the application for the page and for something
the page needs, and the person then reads. [How clients
connect](#how-clients-connect) below shows what difference this makes.

The servers of an interface were all sent the same number of requests a
second: half and then three quarters of the lowest capacity among them. The
capacities were close together. With 2 requests in 100 slow, the three WSGI
servers answered between 1,680 and 1,940 requests a second at most, and the
three ASGI servers between 1,850 and 1,920.

With every request costing the same, there is little to wait behind. On Muru,
gunicorn and uvicorn p90 was within 1.5 ms at both loads. On Granian it was up
to 4.3 ms, because some connections landed on a process that already had
others. In the table, p50 is the median, the time within which half the
requests were answered, and p99 the time within which 99 in every 100 were:

| Response time, even costs (lower is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| p50, 50% load | 1.3 ms | 1.4 ms | 1.2 ms | 1.3 ms | 1.2 ms | 1.3 ms |
| p90, 50% load | 1.3 ms | 1.5 ms | 2.1 ms | 1.3 ms | 1.3 ms | 2.2 ms |
| p99, 50% load | 1.4 ms | 2.7 ms | 3.2 ms | 1.4 ms | 1.3 ms | 3.3 ms |
| p50, 75% load | 1.2 ms | 1.4 ms | 1.4 ms | 1.3 ms | 1.2 ms | 2.1 ms |
| p90, 75% load | 1.3 ms | 1.5 ms | 3.1 ms | 1.3 ms | 1.3 ms | 4.3 ms |
| p99, 75% load | 1.3 ms | 2.2 ms | 4.5 ms | 2.2 ms | 1.4 ms | 8.3 ms |

With 2 requests in 100 slow, p99 is mostly the slow requests themselves, which
take over 51 ms however a server handles them. Both p50 and p90 are made of
fast requests, so they show whether a fast request was held up behind a slow
one:

```{image} ../images/performance/uneven-p90.svg
:alt: p90 response time with 2 requests in 100 slow, for Muru, gunicorn and Granian serving WSGI and Muru, uvicorn and Granian serving ASGI, at 50 and 75 percent load
:width: 100%
```

| Response time, 2 in 100 slow (lower is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| p50, 50% load | 1.3 ms | 1.4 ms | 1.3 ms | 1.3 ms | 1.3 ms | 1.3 ms |
| p90, 50% load | 1.4 ms | 1.5 ms | 7.4 ms | 1.4 ms | 1.4 ms | 33 ms |
| p99, 50% load | 52 ms | 52 ms | 81 ms | 52 ms | 52 ms | 79 ms |
| p50, 75% load | 1.3 ms | 1.4 ms | 2.1 ms | 1.3 ms | 1.3 ms | 8.2 ms |
| p90, 75% load | 6.3 ms | 8.2 ms | 19 ms | 5.5 ms | 8.7 ms | 73 ms |
| p99, 75% load | 57 ms | 56 ms | 123 ms | 55 ms | 54 ms | 138 ms |

- **At half load, Muru, gunicorn and uvicorn seldom held a fast request up.**
  On all of them p90 was within 1.5 ms.

- **At three quarters load, every server held some fast requests up.** With
  more workers busy at once there is less often a free one to choose. Muru,
  gunicorn and uvicorn were close, with p90 between 5.5 and 8.7 ms.

- **A fast request behind a slow one waits longer under ASGI.** A worker of 4
  threads takes turns between the two, so the fast one waits a few
  milliseconds. An event loop finishes the slow one first. It shows most on
  Granian, where fast requests land behind slow ones most often. [ASGI with
  handlers that compute](wsgi-and-asgi.md#asgi-with-handlers-that-compute)
  says what to do about it.

- **Granian's requests waited most.** A connection goes to a process
  whether or not it is busy with a slow request.

Each figure is the median of three runs of 15 seconds. Near capacity the
figures vary from one run to the next. Muru ASGI's three runs at three
quarters load gave 4.2, 5.5 and 7.4 ms, and gunicorn's 6.8, 8.2 and 14 ms, so
differences of that size do not rank two servers.

## How clients connect

Load generators such as `oha`, `wrk` and `hey` open a fixed number of
connections when they start and, unless told otherwise, send every
request of the run over those same connections. Real visitors do not
behave like that. A visitor's connection carries a handful of requests
and is then idle until the browser or the server closes it, and the next
visitor brings a new one.

### Connections kept open

On gunicorn, uvicorn and Granian a connection belongs to the process that
accepted it. With connections that stay open for the whole run, each
process keeps the share of them it started with. When a process is busy,
the requests on its connections wait for it, while other processes sit
idle. Connections that come and go give the server a fresh chance to place
each one.

Muru does not tie requests to a process in this way, because its edge
chooses a worker for each request. **So a benchmark over connections kept
open favors Muru, and makes the other servers look worse than they are for
visitors who connect directly.** The same is true of any server or proxy
that hands out single requests.

The chart and table show by how much. Each server was sent the same
requests at the same rate twice: as visits of two requests, and over 256
connections kept open for the whole run:

```{image} ../images/performance/connections-p90.svg
:alt: p90 response time with 2 requests in 100 slow at 75 percent load, for each server, sent as visits of two requests and over 256 connections kept open
:width: 100%
```

| p90, 2 in 100 slow, 75% load (lower is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| Visits of 2 requests | 6.3 ms | 8.2 ms | 19 ms | 5.5 ms | 8.7 ms | 73 ms |
| 256 connections kept open | 6.3 ms | 97 ms | 43 ms | 16 ms | 117 ms | 92 ms |

Over kept-open connections gunicorn's p90 was 12 times what it was with
visits, and uvicorn's 13 times. Muru's was the same under WSGI, and rose to
about 3 times under ASGI. Its edge places each request either way, so the
connections are unlikely to be the cause. Over 256 connections each request
arrives on its own, and not straight after another, and Muru's figures are
nearer to those for visits of one request in the next table.

### How many requests a visit makes

Two requests to a visit is a judgment. A browser opens several
connections to a site and spreads a page's requests across them, and a
site usually serves its static files from elsewhere, so the application
itself sees few requests on each connection. To show how much the number
matters, the same load was also sent as visits of one request and of six:

| p90, 2 in 100 slow, 75% load (lower is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| Visits of 1 request | 6.4 ms | 22 ms | 39 ms | 11 ms | 23 ms | 88 ms |
| Visits of 2 requests | 6.3 ms | 8.2 ms | 19 ms | 5.5 ms | 8.7 ms | 73 ms |
| Visits of 6 requests | 2.1 ms | 4.0 ms | 10 ms | 3.2 ms | 3.8 ms | 51 ms |

With more requests to a visit, the requests of one visit follow each
other instead of arriving on their own. That evens out the load, and every
server's figure falls.

### Connections left idle

A browser does not close a connection when a page has loaded. It leaves
it open in case another request follows, and the server closes it after a
time without one. A busy site therefore holds many connections that are
doing nothing.

Here the visits of two requests were sent again at half load, and each
left its connection open for 5 seconds after its second request, or until
the server closed it. That kept about 2,100 connections open on Muru under
WSGI and 2,300 under ASGI:

| p90, 2 in 100 slow, 50% load (lower is better) | Muru WSGI | gunicorn | Granian 3.0.0 WSGI | Muru ASGI | uvicorn | Granian 3.0.0 ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| Connections closed at once | 1.4 ms | 1.4 ms | 8.3 ms | 1.4 ms | 1.4 ms | 36 ms |
| Connections left open for 5 seconds | 1.4 ms | 1.5 ms | 8.3 ms | 1.4 ms | 1.4 ms | 34 ms |

Idle connections cost every one of these servers next to nothing.

**Granian before 3.0 was different.** It limited how many connections a
process holds, idle ones included: with 4 processes the limit was 256 each
unless `--backpressure` raised it. Version 2.8.10 was measured in the same way.
Once connections doing nothing had taken its 1,024 places, new ones waited to
be accepted until an idle one closed, over 2,000 of them at a time, and p90
was 10 seconds under WSGI and 14 under ASGI. From 3.0 the setting limits the
requests that wait for Python, so an idle connection takes no place. Behind a
proxy this does not arise with either version, as the proxy holds the idle
connections, not the server.

If a server limits connections, set the limit for the connections its
visitors leave open, not only for the requests in progress.

## Behind nginx

Behind nginx, a server sees nginx's connections and not the visitors'. So
what matters is how nginx connects to the server: over a Unix socket or
TCP, and whether it keeps a pool of connections open or opens one for each
request. [Proxies and TLS](proxies-and-tls.md) lists the four
arrangements, and what each costs a request.

### Where the requests went behind nginx

This is the measurement of [where the requests
went](#where-the-requests-went) again, with nginx in front of each server
over a Unix socket, keeping connections open between requests:

| Given to a busier worker (lower is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| Computing, 50% load | 0.4% | 41% | 83% | 0.4% | 46% | 78% |
| Computing, 75% load | 1.1% | 65% | 87% | 1.2% | 67% | 84% |
| Waiting, 50% load | 0.3% | 74% | 97% | 0.3% | 69% | 100% |
| Waiting, 75% load | 0.4% | 81% | 92% | 0.3% | 64% | 92% |

| p90 of the quick requests (lower is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| Computing, 50% load | 1.7 ms | 11 ms | 205 ms | 2.2 ms | 7.7 ms | 343 ms |
| Computing, 75% load | 6.4 ms | 42 ms | 481 ms | 8.7 ms | 51 ms | 503 ms |
| Waiting, 50% load | 32 ms | 61 ms | 1,666 ms | 32 ms | 33 ms | 109 ms |
| Waiting, 75% load | 50 ms | 810 ms | 2,478 ms | 34 ms | 38 ms | 581 ms |

- **Muru shared requests as it did with nothing in front.** Its edge puts
  the requests nginx sends into one queue, whichever connection each came
  on.

- **gunicorn and uvicorn lost the advantage they had with requests that
  compute.** nginx sends a request on any connection it has idle, whether
  or not the process at the other end is busy, so requests were shared
  about as evenly as by chance.

- **Granian over a Unix socket gave most requests to a worker that was
  already busier.** With requests that wait at half load, one ASGI process
  took all of them.

  The cause is how Granian listens. On a TCP port each of its processes has
  a listening socket of its own, and the kernel spreads connections across
  them. It cannot do that on a Unix socket, so there the processes share
  one. A process that already has work is awake to accept, so it takes the
  next connection as well. The figures over TCP, in the next table, are
  far better.

### Response times in the four arrangements

This is the measurement of [requests of uneven
cost](#requests-of-uneven-cost), as the same visits at the same rates, in
each arrangement. A fast request takes about 1.3 ms with nothing in its
way:

```{image} ../images/performance/proxy-uneven-p90.svg
:alt: p90 response time with 2 requests in 100 slow at 50 percent load, for each server with no proxy and behind nginx in four arrangements
:width: 100%
```

| p90, 2 in 100 slow (lower is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| No proxy, 50% load | 1.4 ms | 1.5 ms | 7.4 ms | 1.4 ms | 1.4 ms | 33 ms |
| Unix socket, keepalive, 50% load | 1.4 ms | 3.8 ms | 8.2 ms | 1.5 ms | 3.2 ms | 137 ms |
| Unix socket, connection per request, 50% load | 1.4 ms | 1.5 ms | 149 ms | 1.5 ms | 1.4 ms | 573 ms |
| TCP, keepalive, 50% load | 1.5 ms | 3.9 ms | 6.2 ms | 1.5 ms | 10 ms | 5.3 ms |
| TCP, connection per request, 50% load | 1.5 ms | 1.6 ms | 8.5 ms | 1.5 ms | 1.6 ms | 47 ms |
| No proxy, 75% load | 6.3 ms | 8.2 ms | 19 ms | 5.5 ms | 8.7 ms | 73 ms |
| Unix socket, keepalive, 75% load | 5.0 ms | 36 ms | 513 ms | 8.2 ms | 42 ms | 497 ms |
| Unix socket, connection per request, 75% load | 4.1 ms | 11 ms | 623 ms | 11 ms | 13 ms | 624 ms |
| TCP, keepalive, 75% load | 6.0 ms | 37 ms | 8.4 ms | 6.3 ms | 51 ms | 52 ms |
| TCP, connection per request, 75% load | 4.3 ms | 18 ms | 25 ms | 8.0 ms | 17 ms | 111 ms |

- **Muru's p90 at half load was 1.4 to 1.5 ms in every arrangement,** as with
  nothing in front of it. At three quarters load it was 4 to 6 ms in every
  arrangement under WSGI, and at most 11 ms under ASGI.

- **gunicorn and uvicorn did better with a connection for each request.** A
  process that is free accepts each one, much as with nothing in front. With a
  pool kept open, their p90 at three quarters load was 36 to 51 ms, against 11
  to 18 ms.

- **A pool of connections therefore costs these servers something as well
  as saving something.** It [lowers the cost of each
  request](proxies-and-tls.md#hello-world-behind-nginx), and shares requests
  less well when their costs differ.

- **Granian did best over TCP with a pool of connections.** With WSGI workers
  its p90 was then 6.2 ms at half load and 8.4 ms at three quarters, better
  than with nothing in front. Over a Unix socket, fast requests were held up
  for hundreds of milliseconds at three quarters load, and in most cases at
  half load too.

## What to look for

Each of these can be looked for in your own application, on any server:

| What you see | What can cause it | How to check |
| --- | --- | --- |
| Fast requests are sometimes slow, with CPU to spare | they wait behind a slow one in a busy worker, while another is free | send 2 slow requests in 100, at random moments, and read p90 of the fast ones alone |
| One worker process is busy and the others are nearly idle | processes that share a listening socket, where the same one accepts most connections | under load, compare the CPU of each process, and count its connections with `ss -tnp` |
| A benchmark finds long waits that visitors do not report, or the other way round | the load generator keeps its connections open, and visitors do not | run once with connections kept open and once with a new one for each request |
| Response times got worse behind nginx, with no more traffic | nginx's connections stay with some of the processes | compare a pool of connections with one for each request, and a Unix socket with TCP |
| New visitors wait for seconds, with little CPU in use | connections left idle have taken every place a process has | count the open connections against the server's limit, and look at `Recv-Q` for its port in `ss -ltn`, the connections waiting to be accepted |
| Fast requests wait on an ASGI server however well they are shared | a slow request holds the worker's event loop | see [ASGI with handlers that compute](wsgi-and-asgi.md#asgi-with-handlers-that-compute) |
| On Muru, `queue` rises in the [request phases](../howto/metrics.md#reading-the-phases) | every worker is full, so there is no free one to choose | add workers, if there are cores for them, or make the slow requests cheaper |

## Choosing

- **If requests cost much the same,** any of these servers shares them well
  enough, and this page need not decide anything.

- **If you are choosing how many workers to run,** see [Adding
  workers](throughput.md#adding-workers) for what limits them, and
  [Scaling](../howto/scaling.md) for how to set the number.

- **If some requests take far longer than the rest,** prefer a server that
  chooses a worker for each request, as Muru does, or run well below
  capacity. At half load the difference between Muru, gunicorn and uvicorn
  was small for requests that compute.

- **If requests mostly wait and run on threads,** the difference is largest on
  gunicorn. Set its `--worker-connections` to one more than the threads, or to
  the number of threads behind a proxy on the same machine, so that a full
  process stops accepting. For a handler that blocks for 20 ms on 8 threads, at
  three quarters load, a limit of 9 brought gunicorn's p90 from 1,736 ms to
  22 ms, and one of 8 to 20 ms. Muru's was 20 ms. gunicorn then keeps one idle
  connection open in each process, or none, so most visitors need a new
  connection for their next page, and a handshake with it over HTTPS. [ASGI
  with synchronous code](wsgi-and-asgi.md#asgi-with-synchronous-code) has the
  rest of that measurement.

- **If gunicorn or uvicorn is behind nginx and costs differ,** compare a
  connection for each request with a pool of them, under your own traffic.

- **If Granian is behind nginx,** connect over TCP and keep the connections
  open. If it is version 2.8 or earlier and not behind a proxy, raise
  `--backpressure` for the connections that visitors leave open. Later
  versions do not need it.

- **Give slow requests workers of their own** where the path says which
  they are. In Muru that is a [worker group](../howto/worker-groups.md), and it
  keeps slow requests away from fast ones whatever the load.

## Where the figures come from

The figures on this page are from the same machine, servers and method as
those of [Benchmarking your own
application](benchmarking.md#where-the-figures-come-from). Granian was version
2.8.10, except in [Connections left idle](#connections-left-idle), where it was
3.0.0. Every ASGI server ran on uvloop.

The response times are from requests sent as visits, except where a table
says that connections were kept open. A visit's first request is timed
from when the visit was due, so its time includes connecting and any wait
for the server to accept the connection.

In [Where the requests went](#where-the-requests-went), a worker counts as
having a request from when the client sent it until the handler returned.
For WSGI, requests sent while every worker already had 4, as many as it has
threads, are left out, since a server that holds such a request until a
thread is free had no choice to make. The rates were half and three
quarters of what the slowest server of the interface could serve for the
handler that computes, and 203 and 305 requests a second on every server
for the one that waits.
