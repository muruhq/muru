# Performance

This page puts Muru beside gunicorn, uvicorn and Granian twice: with one
worker each and nothing around them, and then as each would be deployed for
a site on HTTPS. The pages [listed at the end](#the-details) explain the
figures and go on to what they leave out.

It is not a ranking. The four servers are built in different ways and do
different amounts of work for a request, and each meets its limits in a
different place. A peak also belongs to the machine as much as to the
server: these were all measured on [one computer of 8
cores](performance/benchmarking.md#where-the-figures-come-from), and on
another the figures and even their order can differ.

In short:

- **For a handler that does some work, the choice of server hardly changes
  how many requests you can serve.** At 5 ms of Python for each, all four
  answered about the same.

- **For a handler that does almost nothing, Granian answers the most,** and
  uvicorn alone uses far less CPU for a request than Muru does.

- **Muru does the work of the proxy as well.** Beside gunicorn and uvicorn
  with nginx in front of them, as they are usually run, much of that
  difference goes, and in some cases it turns around.

- **What visitors notice is how long they wait,** and that depends more on
  how a server shares requests among its workers than on its peak.

## One worker

A handler that returns 14 bytes measures the server and nothing else. Each
server ran one worker process, with 5 cores to use:

| One worker, 14 byte response | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| Requests a second, peak (higher is better) | 26,100 | 6,200 | 76,700 | 33,200 | 27,700 | 76,300 |
| CPU time for a request (lower is better) | 0.130 ms | 0.251 ms | 0.028 ms | 0.128 ms | 0.036 ms | 0.025 ms |
| Cores used, of 5 | 3.4 | 1.6 | 2.2 | 4.2 | 1.0 | 1.9 |

A Muru worker comes with a second process, the edge, which accepts the
connections. That is why it used 3 to 4 cores, and most of why a request
costs it more CPU than it costs Granian or uvicorn. It also means that a
small machine is full with one Muru worker answering requests like these, so
more workers add little. [Throughput](performance/throughput.md) takes these
figures apart and adds workers and cores one at a time.

## As each would be deployed

A site is served over HTTPS, and something has to do the TLS, hold slow
clients' connections and serve static files. gunicorn's documentation
strongly recommends a proxy for that, and uvicorn's recommends nginx. Muru
and Granian can take connections from the internet themselves. So here Muru
and Granian do their own TLS, and gunicorn and uvicorn have nginx in front
of them to do it.

nginx can connect to the server afresh for each request, or keep a pool of
connections to it open. Which it does depends on its version and on how it
is configured, and it changes the result, so both are shown:

```{image} images/performance/sites-peak.svg
:alt: Peak requests a second over HTTPS for Muru and Granian on their own and for gunicorn and uvicorn behind nginx, with 1 and 4 workers, for a 14 byte response over connections kept open and over new ones, and for a handler that computes for 5 ms
:width: 100%
```

| Requests a second over HTTPS, 4 workers, peak (higher is better) | A 14 byte response, connections kept open | A 14 byte response, a new connection for each | 5 ms of Python |
| --- | --- | --- | --- |
| Muru WSGI | 31,900 | 11,300 | 782 |
| Granian WSGI | 174,600 | 13,900* | 715 |
| gunicorn behind nginx, a connection per request | 13,500 | 6,500 | 718 |
| gunicorn behind nginx, connections kept open | 20,600 | 6,400 | 705 |
| Muru ASGI | 31,400 | 10,300 | 763 |
| Granian ASGI | 134,000 | 13,600* | 753 |
| uvicorn behind nginx, a connection per request | 33,300 | 7,500 | 765 |
| uvicorn behind nginx, connections kept open | 73,000 | 8,800 | 754 |

\* The load generator held this back, so the server could have answered
more.

**The machine held back most of the other figures for the small response.**
Muru, gunicorn and uvicorn together with nginx, and Granian WSGI over
connections kept open all used 4.6 to 5.0 of the 5 cores. So these figures
say as much about the number of cores as about the servers. It shows most
on Muru, where one ASGI worker and the edge already used 4.2 of them and 4
workers answered hardly more. Given more cores the same workers answer
more: without TLS, [twice as many on 6 cores as on
3](performance/throughput.md#the-same-workers-with-more-cores). gunicorn
and uvicorn behind nginx were as short of cores, and would probably gain
too.

- **Muru answered about as many requests as uvicorn behind nginx,** where
  nginx connects for each request as in uvicorn's own example, and more than
  twice as many as gunicorn behind nginx. With a pool of connections uvicorn
  answered over twice as many as Muru, and gunicorn two thirds as many.

- **When each request brings a new connection, Muru answered more than
  either.** Most of the work is then the TLS handshake, and nginx takes more
  CPU for one than Muru's edge.

- **With new connections, gunicorn and uvicorn are close because the figures
  are mostly nginx's.** Its 6 worker processes shared the 5 cores with the
  server and used 3.4 to 4.4 of them, mostly on handshakes. Over connections
  kept open, where there are few, the two are far apart. [Proxies and
  TLS](performance/proxies-and-tls.md#as-each-server-would-be-deployed)
  shows how the cores were divided.

- **Granian answered the most of these small requests, by a wide margin
  over connections kept open.** It does its own TLS and has no second
  process.

- **At 5 ms of Python the largest figure is 11% above the smallest.** Four
  workers that compute can answer no more than about 800 requests a second
  on any server.

### How long requests take

A site runs well below its peak. Here each request computes in Python for
1 ms, and 2 in every 100 for 50 ms more. The servers of an interface were
sent the same number of requests a second, at half and at three quarters of
what the slowest of them could answer. The figure is the time within which
nine requests in ten were answered, so it says how long fast requests were
held up behind the slow ones:

| Time within which 9 in 10 requests were answered (lower is better) | Half load | Three quarters load |
| --- | --- | --- |
| Muru WSGI | 1.8 ms | 6.3 ms |
| Granian WSGI | 7.2 ms | 23 ms |
| gunicorn behind nginx, a connection per request | 2.0 ms | 12 ms |
| gunicorn behind nginx, connections kept open | 3.7 ms | 30 ms |
| Muru ASGI | 1.8 ms | 11 ms |
| Granian ASGI | 43 ms | 65 ms |
| uvicorn behind nginx, a connection per request | 2.0 ms | 16 ms |
| uvicorn behind nginx, connections kept open | 6.7 ms | 54 ms |

- **At half load Muru, and gunicorn and uvicorn with a connection for each
  request, held up almost nothing.** The request itself is 1.3 ms of that.

- **A pool of connections to gunicorn or uvicorn raised the peak and made
  fast requests slower.** Each connection leads to one worker process, busy
  or not.

- **Granian held up more of them.** The kernel gives each of its processes an
  even share of the connections, whether or not the process is busy.

- **Muru's edge chooses a worker for each request,** which is part of what
  its CPU time buys. At three quarters load it had the shortest time under
  WSGI. Under ASGI it and uvicorn with a connection for each request are too
  close to rank.

[Workers and load balancing](performance/load-balancing.md) shows where the
requests went.

## What to take from this

- **If your requests take milliseconds,** as those of most Django, Flask and
  FastAPI applications do, choose a server for how it runs, deploys and
  shares out requests, and not for its peak.

- **If you serve tens of thousands of tiny requests a second,** a server
  that does less for each of them suits better than Muru. Granian is the one
  of these four to look at first.

- **Compare servers as you would deploy them,** with the proxy if they need
  one, with TLS, and with your own application.

## The details

- [Throughput](performance/throughput.md): what limits a server's peak as
  workers and cores are added, what a request costs Muru and where that cost
  goes, and when it matters.

- [Proxies and TLS](performance/proxies-and-tls.md): what nginx in front of
  a server costs, how best to connect it, and what a TLS handshake adds.

- [Workers and load balancing](performance/load-balancing.md): which worker
  gets each request, and why fast requests sometimes wait behind slow ones.

- [WSGI and ASGI under load](performance/wsgi-and-asgi.md): what happens
  when a handler computes on an event loop, when threads run out, and when
  many connections stay open.

- [Free threading](performance/free-threading.md): what a build of Python
  without the GIL changes, and what holds its threads up instead.

- [Scaling model](performance/scaling-model.md): an experimental calculator
  that estimates how many requests a second Muru could answer with your
  application, workers and cores, and how much memory its edge needs.

- [Benchmarking your own application](performance/benchmarking.md): what a
  chart of requests per second leaves out, signs of trouble to look for, how
  to measure your own application, and how these figures were measured.

```{toctree}
:hidden:

performance/throughput
performance/proxies-and-tls
performance/load-balancing
performance/wsgi-and-asgi
performance/free-threading
performance/scaling-model
performance/benchmarking
```
