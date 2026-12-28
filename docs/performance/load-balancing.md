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
[peak](throughput.md#adding-workers) does. Each server had 4 worker
processes and 6 cores, and was sent at most three quarters of what the
slowest server of its kind could answer. No server used more than 3.7 of
the 6 cores at those rates, so a request that waited was waiting for a busy
worker, and not for a core.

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
| Computing, 50% load | 0.5% | 7.9% | 42% | 0.8% | 8.2% | 48% |
| Computing, 75% load | 1.2% | 26% | 59% | 2.6% | 31% | 65% |
| Waiting, 50% load | 0.3% | 73% | 63% | 0.2% | 74% | 63% |
| Waiting, 75% load | 0.5% | 78% | 69% | 0.4% | 71% | 65% |

For comparison, this is how many would have gone to a busier worker if
each request had gone to a worker picked at random. It is a baseline to read
the table above against, and differs between servers because it depends on
how evenly loaded the workers already were:

| Expected by chance | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| Computing, 50% load | 37% | 38% | 42% | 41% | 38% | 47% |
| Computing, 75% load | 47% | 51% | 58% | 52% | 50% | 64% |
| Waiting, 50% load | 50% | 65% | 63% | 50% | 64% | 63% |
| Waiting, 75% load | 53% | 69% | 69% | 53% | 67% | 66% |

- **Muru gave a request to a busier worker at most 3 times in 100.** The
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

The table gives the 90th percentile of the quick requests alone, the time
within which nine in ten of them were answered. With nothing in its way, a
quick request that computes takes about 1.3 ms, and one that waits about
31 ms:

| 90th percentile of the quick requests (lower is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| Computing, 50% load | 1.6 ms | 2.7 ms | 6.4 ms | 2.3 ms | 1.6 ms | 37 ms |
| Computing, 75% load | 6.4 ms | 13 ms | 19 ms | 12 ms | 12 ms | 75 ms |
| Waiting, 50% load | 32 ms | 71 ms | 43 ms | 32 ms | 33 ms | 34 ms |
| Waiting, 75% load | 51 ms | 1,664 ms | 120 ms | 34 ms | 35 ms | 39 ms |

- **Badly shared requests cost most when they compute.** On Granian ASGI, a
  quick request that landed behind a slow one waited for all of it, since
  an event loop runs one thing at a time.

- **For requests that wait, sharing mattered little under ASGI.** An event
  loop holds many waiting requests at once, so a worker with more of them
  is not much slower. On all three ASGI servers nine in ten were answered
  within 40 ms.

- **It mattered a great deal under WSGI, where each worker has 4 threads.**
  A worker given more requests than it has threads makes the rest wait,
  while other workers have threads free. gunicorn's 90th percentile at
  three quarters load was over 1.6 seconds. Muru's was 51 ms, because at
  that load all 16 threads were sometimes busy at once.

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
second: half and then three quarters of the lowest capacity among them.
The capacities were close together. With 2 requests in 100 slow, the
three WSGI servers answered between 1,680 and 1,920 requests a second at
most, and the three ASGI servers between 1,890 and 1,930.

With every request costing the same, there is little to wait behind.
Muru, gunicorn and uvicorn answered nine requests in ten within 1.5 ms at
both loads. Granian took up to 5.2 ms, because some connections landed on
a process that already had others:

| Response time, even costs (lower is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| Median, 50% load | 1.3 ms | 1.4 ms | 1.2 ms | 1.3 ms | 1.2 ms | 1.3 ms |
| 90th percentile, 50% load | 1.4 ms | 1.5 ms | 2.1 ms | 1.4 ms | 1.3 ms | 2.3 ms |
| 99th percentile, 50% load | 1.4 ms | 2.6 ms | 3.2 ms | 1.9 ms | 1.3 ms | 4.2 ms |
| Median, 75% load | 1.3 ms | 1.4 ms | 1.4 ms | 1.3 ms | 1.2 ms | 2.1 ms |
| 90th percentile, 75% load | 1.4 ms | 1.5 ms | 3.1 ms | 1.4 ms | 1.3 ms | 5.2 ms |
| 99th percentile, 75% load | 1.4 ms | 1.8 ms | 4.3 ms | 2.2 ms | 1.4 ms | 8.6 ms |

With 2 requests in 100 slow, the 99th percentile is mostly the slow
requests themselves, which take over 51 ms however a server handles them.
The median and the 90th percentile are made of fast requests, so they show
whether a fast request was held up behind a slow one:

```{image} ../images/performance/uneven-p90.svg
:alt: 90th percentile response time with 2 requests in 100 slow, for Muru, gunicorn and Granian serving WSGI and Muru, uvicorn and Granian serving ASGI, at 50 and 75 percent load
:width: 100%
```

| Response time, 2 in 100 slow (lower is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| Median, 50% load | 1.3 ms | 1.4 ms | 1.3 ms | 1.3 ms | 1.3 ms | 1.3 ms |
| 90th percentile, 50% load | 1.4 ms | 1.4 ms | 6.5 ms | 1.4 ms | 1.4 ms | 39 ms |
| 99th percentile, 50% load | 53 ms | 52 ms | 73 ms | 52 ms | 52 ms | 83 ms |
| Median, 75% load | 1.3 ms | 1.4 ms | 2.1 ms | 1.4 ms | 1.3 ms | 8.6 ms |
| 90th percentile, 75% load | 2.4 ms | 7.9 ms | 22 ms | 9.3 ms | 11 ms | 70 ms |
| 99th percentile, 75% load | 55 ms | 55 ms | 122 ms | 58 ms | 57 ms | 153 ms |

- **At half load, Muru, gunicorn and uvicorn seldom held a fast request
  up.** Nine requests in ten were answered within 1.5 ms on all of them.

- **At three quarters load, every server held some fast requests up.**
  With more workers busy at once there is less often a free one to choose.
  Muru's 90th percentile was 2.4 ms under WSGI, the lowest of the six.
  Under ASGI, Muru and uvicorn were level, at 9.3 and 11 ms.

- **ASGI is held up more than WSGI on the same server.** A worker of 4
  threads takes turns between a slow request and a fast one, so the fast
  one waits a few milliseconds. An event loop finishes the slow one first.
  [ASGI with handlers that
  compute](wsgi-and-asgi.md#asgi-with-handlers-that-compute) says what to
  do about it.

- **Granian's requests waited most.** A connection goes to a process
  whether or not it is busy with a slow request.

Each figure is the median of three runs of 15 seconds. Near capacity the
figures vary from one run to the next. Muru ASGI's three runs at three
quarters load gave 7.6, 9.3 and 11 ms, and uvicorn's 8.7, 11 and 13 ms, so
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
:alt: 90th percentile response time with 2 requests in 100 slow at 75 percent load, for each server, sent as visits of two requests and over 256 connections kept open
:width: 100%
```

| 90th percentile, 2 in 100 slow, 75% load (lower is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| Visits of 2 requests | 2.4 ms | 7.9 ms | 22 ms | 9.3 ms | 11 ms | 70 ms |
| 256 connections kept open | 6.3 ms | 85 ms | 33 ms | 30 ms | 101 ms | 102 ms |

Over kept-open connections gunicorn's 90th percentile was 11 times what it
was with visits, and uvicorn's 9 times. Muru's rose too, to about 3 times.
Its edge places each request either way, so the connections are unlikely
to be the cause. Over 256 connections each request arrives on its own, and
not straight after another, and Muru's figures are close to those for
visits of one request in the next table.

### How many requests a visit makes

Two requests to a visit is a judgment. A browser opens several
connections to a site and spreads a page's requests across them, and a
site usually serves its static files from elsewhere, so the application
itself sees few requests on each connection. To show how much the number
matters, the same load was also sent as visits of one request and of six:

| 90th percentile, 2 in 100 slow, 75% load (lower is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| Visits of 1 request | 6.4 ms | 21 ms | 41 ms | 35 ms | 23 ms | 88 ms |
| Visits of 2 requests | 2.4 ms | 7.9 ms | 22 ms | 9.3 ms | 11 ms | 70 ms |
| Visits of 6 requests | 2.3 ms | 3.8 ms | 8.6 ms | 3.5 ms | 3.4 ms | 56 ms |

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

| 90th percentile, 2 in 100 slow, 50% load (lower is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| Connections closed at once | 1.4 ms | 1.5 ms | 8.2 ms | 1.4 ms | 1.4 ms | 39 ms |
| Connections left open for 5 seconds | 1.4 ms | 1.5 ms | 10,589 ms | 1.5 ms | 1.4 ms | 14,323 ms |

Idle connections cost Muru, gunicorn and uvicorn next to nothing.
Granian limits how many connections a process holds, idle ones included:
with 4 processes the limit is 256 each unless `--backpressure` raises it.
Once its 1,024 places were taken by connections doing nothing, new ones
waited to be accepted until an idle one closed, over 2,000 of them at a
time, and requests took seconds. Behind a proxy this does not arise, as
the proxy holds the idle connections, not the server.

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
| Computing, 50% load | 0.5% | 43% | 89% | 0.8% | 49% | 89% |
| Computing, 75% load | 1.2% | 67% | 86% | 2.4% | 68% | 86% |
| Waiting, 50% load | 0.2% | 76% | 100% | 0.3% | 64% | 100% |
| Waiting, 75% load | 0.3% | 84% | 90% | 0.2% | 68% | 93% |

| 90th percentile of the quick requests (lower is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| Computing, 50% load | 1.8 ms | 13 ms | 157 ms | 2.3 ms | 13 ms | 152 ms |
| Computing, 75% load | 6.4 ms | 38 ms | 528 ms | 12 ms | 53 ms | 424 ms |
| Waiting, 50% load | 32 ms | 61 ms | 1,059 ms | 32 ms | 33 ms | 81 ms |
| Waiting, 75% load | 50 ms | 692 ms | 2,367 ms | 34 ms | 38 ms | 694 ms |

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
:alt: 90th percentile response time with 2 requests in 100 slow at 50 percent load, for each server with no proxy and behind nginx in four arrangements
:width: 100%
```

| 90th percentile, 2 in 100 slow (lower is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| No proxy, 50% load | 1.4 ms | 1.4 ms | 6.5 ms | 1.4 ms | 1.4 ms | 39 ms |
| Unix socket, keepalive, 50% load | 1.4 ms | 6.3 ms | 48 ms | 1.5 ms | 4.3 ms | 163 ms |
| Unix socket, connection per request, 50% load | 1.5 ms | 1.5 ms | 227 ms | 1.5 ms | 1.4 ms | 488 ms |
| TCP, keepalive, 50% load | 1.5 ms | 5.3 ms | 2.8 ms | 1.5 ms | 6.8 ms | 22 ms |
| TCP, connection per request, 50% load | 1.5 ms | 1.6 ms | 11 ms | 1.6 ms | 1.5 ms | 49 ms |
| No proxy, 75% load | 2.4 ms | 7.9 ms | 22 ms | 9.3 ms | 11 ms | 70 ms |
| Unix socket, keepalive, 75% load | 4.4 ms | 39 ms | 480 ms | 7.6 ms | 52 ms | 446 ms |
| Unix socket, connection per request, 75% load | 6.4 ms | 9.9 ms | 602 ms | 9.8 ms | 9.2 ms | 626 ms |
| TCP, keepalive, 75% load | 4.5 ms | 36 ms | 8.3 ms | 8.9 ms | 56 ms | 64 ms |
| TCP, connection per request, 75% load | 4.4 ms | 14 ms | 37 ms | 12 ms | 18 ms | 126 ms |

- **Muru's 90th percentile at half load was 1.4 to 1.6 ms in every
  arrangement,** as with nothing in front of it. At three quarters load it
  was under 10 ms in every arrangement under WSGI, and at most 12 ms under
  ASGI.

- **gunicorn and uvicorn did better with a connection for each request.**
  A process that is free accepts each one, much as with nothing in front.
  With a pool kept open, their 90th percentile at three quarters load was
  36 to 56 ms, against 9 to 18 ms.

- **A pool of connections therefore costs these servers something as well
  as saving something.** It [lowers the cost of each
  request](proxies-and-tls.md#hello-world-behind-nginx), and shares requests
  less well when their costs differ.

- **Granian did best over TCP with a pool of connections.** Its WSGI
  workers then answered nine requests in ten within 2.8 ms at half load
  and 8.3 ms at three quarters, better than with nothing in front. Over a
  Unix socket, fast requests were held up for tens or hundreds of
  milliseconds at either load.

## What to look for

Each of these can be looked for in your own application, on any server:

| What you see | What can cause it | How to check |
| --- | --- | --- |
| Fast requests are sometimes slow, with CPU to spare | they wait behind a slow one in a busy worker, while another is free | send 2 slow requests in 100, at random moments, and read the 90th percentile of the fast ones alone |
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

- **If requests mostly wait and run on threads,** the difference is largest
  on gunicorn. Setting `--worker-connections` to about twice the threads
  makes a full process stop accepting. For a handler that blocks for 20 ms
  on 8 threads, at three quarters load, setting it to 16 brought gunicorn's
  90th percentile from 1,719 ms to 34 ms. Muru's was 20 ms. [ASGI with
  synchronous code](wsgi-and-asgi.md#asgi-with-synchronous-code) has the
  rest of that measurement.

- **If gunicorn or uvicorn is behind nginx and costs differ,** compare a
  connection for each request with a pool of them, under your own traffic.

- **If Granian is behind nginx,** connect over TCP and keep the connections
  open. If it is not behind a proxy, raise `--backpressure` for the
  connections that visitors leave open.

- **Give slow requests workers of their own** where the path says which
  they are. In Muru that is a [worker group](../howto/worker-groups.md), and it
  keeps slow requests away from fast ones whatever the load.

## Where the figures come from

The figures on this page are from the same machine, servers and method as
those of [Benchmarking your own
application](benchmarking.md#where-the-figures-come-from). Every ASGI
server ran on uvloop.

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
