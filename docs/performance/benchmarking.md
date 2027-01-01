# Benchmarking your own application

The figures that decide how a server behaves in production are your own.
This page says what a chart of requests per second leaves out, lists the
signs of trouble that the measurements on the other pages found and how to
look for each, and gives a way to benchmark an application that avoids the
mistakes we made or saw. It ends with how the figures in this section were
measured.

## What a throughput figure does not show

Most of what decides how a server behaves in production is outside a
hello-world test. Each of these is worth measuring, or at least asking
about, for any server.

### Response time at the load you run

A site is sized to run at a half to three quarters of its capacity, so that a
burst has somewhere to go. Measure there, at a fixed request rate, and read
p95 and p99 of the response time as well as p50. These are percentiles: p50,
the median, is the time within which half the requests were answered, p90 the
time within which 9 in 10 were, and p95 and p99 the times within which 95 and
99 in every 100 were. Two servers with the same peak throughput can have quite
different tails at 70% of it.

### Requests of uneven cost

Real traffic mixes fast requests with slow ones. What happens to a fast
request that arrives while the slow ones are running depends on which
worker it is given to, and servers decide that differently. Muru's edge
gives each request to the worker with the fewest. On gunicorn, uvicorn and
Granian a request goes to the process that has its connection, even while
another process is free.

With 2 requests in 100 taking 50 ms longer than the rest, at three quarters
load, p90 was 6.3 ms on Muru WSGI, 8.2 ms on gunicorn and 19 ms on Granian
WSGI. Under ASGI it was 5.5 ms on Muru, 8.7 ms on uvicorn and 73 ms on
Granian. None of that shows in a peak.

[Workers and load balancing](load-balancing.md) has the measurements: where
each server sent its requests, and how long fast ones were held up.

### How the clients connect changes the result

Most load generators open their connections once and keep them for the whole
run. Real visitors bring a connection each, use it for a few requests and
leave it idle. Where a connection belongs to one worker process, as on
gunicorn, uvicorn and Granian, that changes the result: at three quarters load
gunicorn's p90 was 8.2 ms with visitors who come and go, and 97 ms over
connections kept open.

**A benchmark over connections kept open therefore favors Muru,** which
chooses a worker for each request. [How clients
connect](load-balancing.md#how-clients-connect) measures it, along with
visits of different lengths and connections left idle.

### Overload

Past its capacity a server has to do something with the requests it
cannot serve. Look for whether they queue without limit, whether a
request that has waited too long is answered or left to hang, whether
the server runs requests for clients that have left, and whether it
recovers as soon as the load falls. [Overload](overload.md) measures all of
that on four servers: with half as many requests again as they could serve,
gunicorn, uvicorn and Granian under ASGI answered nobody for 16 to 29 seconds.

Muru answers a request 503 when it has waited for its [queue
timeout](../howto/timeouts.md), and at once when it would not be reached in
that time. [While the workers are
behind](../howto/timeouts.md#when-the-workers-are-behind) it may wait for a
fifth of it. At most [2,500 requests
wait](../howto/timeouts.md#how-many-requests-may-wait) for a worker, or
500 under `muructl serve`, unless set otherwise, and one more is answered
503 too. The [metrics](../howto/metrics.md) count each. A benchmark that
sends more than the workers can serve so measures the refusals as well: a
response time that includes them says little, since a refusal takes less
than a millisecond.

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

The measurements on these pages found servers in trouble in a few
recurring ways. Each comes from how a server is built, and each can be
looked for in your own application:

| What you see | What can cause it | Where it shows | How to check |
| --- | --- | --- | --- |
| More workers do not raise the peak | the machine's CPU is full, or the load generator's is | [Muru and Granian here](throughput.md#adding-workers), at a few workers | watch the CPU of the server and of the generator during the run |
| The peak falls by a third or more behind a proxy | the proxy costs more CPU than the server does | [Granian](proxies-and-tls.md#hello-world-behind-nginx) | measure with the proxy, over a Unix socket and with connections kept open |
| Fast requests are sometimes slow, with CPU to spare | they wait in a busy worker while another is free | servers [whose processes accept connections](load-balancing.md#where-the-requests-went) | send 2 slow requests in 100 and read p90 |
| It gets worse behind a proxy, or with connections kept open | the proxy's connections stay with some of the processes | [the same servers](load-balancing.md#behind-nginx) | compare visits that come and go with connections kept open |
| The server is busy and clients report timeouts | it runs requests whose clients have left | [servers with no limit on the wait](overload.md#clients-that-give-up) | send more than it can serve from clients that give up, and count the answers |
| Every request on a worker stalls at once | a handler computes on the event loop | [ASGI servers](wsgi-and-asgi.md#asgi-with-handlers-that-compute) | look for requests that take as long as the slowest handler |
| Requests wait with the CPU idle | every thread, or every place on the loop, is taken by one that waits | [WSGI with few threads](wsgi-and-asgi.md#wsgi-with-requests-that-wait), and [ASGI with a low limit](wsgi-and-asgi.md#enough-places-for-the-requests-in-flight) | raise the threads or the concurrency and measure again |
| New connections are slow over HTTPS | full handshakes, or TLS done in the worker | [servers that do TLS in Python's process](proxies-and-tls.md#what-tls-adds) | measure with new connections, and count the sessions resumed |
| More threads do not help without the GIL | threads share a lock or the same objects | [free-threaded builds](free-threading.md#threads-that-share-objects) | compare 1, 2 and 4 threads in one process |

## Benchmarking your own application

A measurement of your application under your traffic is worth more than
any published figure, ours included.

1. **Use your handlers and your mix of requests.** Take a few
   representative paths in the proportions they are requested, with the
   database and the services they call, or stand-ins that take as long.

2. **Measure the arrangement you will deploy.** Put the proxy that will be
   in front of the server in front of it, configured as it will be, and run
   Muru under `muructl serve` or the daemon, not `muructl run`. [Proxies
   and TLS](proxies-and-tls.md) and [Measure Muru as it is
   deployed](throughput.md#measure-muru-as-it-is-deployed) show how much
   either changes the figures.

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

7. **Find the capacity, then measure below it.** Raise the request rate until
   the response time climbs without settling. Then run at 50% and 75% of that
   rate, at a fixed rate and for several minutes, and record p50, p95 and p99.
   A load generator may count refused requests, and those it cut off when the
   time was up, among the requests a second. Divide the requests answered 200
   by the seconds instead.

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

Every figure on the pages of this section was measured on Linux (Ubuntu,
kernel 7.0), on a computer with an AMD Ryzen 7 5800H processor, which has 8
cores alike, and not in a virtual machine. The processor's clock was held
at 3.2 GHz, with its boost turned off, so that a measurement did not depend
on how warm the computer was.

The servers, and nginx where it was in front of them, were kept to 6 of the
cores and the load generators to the other 2, so the load generators took
no CPU from the servers. The fastest servers can answer more small
responses than a load generator on 2 cores can ask for, and each new
connection costs the load generator about as much as it does a server. So
where the most requests a second of the 14 byte response was measured with no
proxy, or with a new connection for each request and nginx in front, the
servers had 5 cores and the load generator 3. In [The same workers with
more cores](throughput.md#the-same-workers-with-more-cores) the servers had
3 to 6 and the load generator 3, or 2 beside a server with 6. In [As each
server would be
deployed](proxies-and-tls.md#as-each-server-would-be-deployed) the server
and nginx had 5 between them. Each figure is the median of two or three
runs of 5 to 20 seconds.

The servers ran on CPython 3.15.3 with the GIL: Muru 0.1.0a50, gunicorn
27.0.1, uvicorn 0.56.0 with httptools 0.9.0, and Granian 2.8.10, with uvloop
0.24.0 under every ASGI server.

Granian 3.0.0 changed what it does when many connections are open and when
more requests arrive than it can serve, so what depends on that was measured
with 3.0.0 instead: all of [Overload](overload.md), [Connections left
idle](load-balancing.md#connections-left-idle), and [When the places run
out](wsgi-and-asgi.md#when-the-places-run-out). The tables there name the
version. Every other figure for Granian is of 2.8.10.

nginx 1.28.3 was in front of them only where a
page says so. Muru ran under the daemon, `muructl daemon run` with the
application applied, with its access log and compression off, and the other
servers logged nothing for a request. Its `muructl` was built as the published
wheels are, with profile-guided optimization, which a plain build from source
does not have.

Two load generators were used:

- **oha 1.16.0** measured every peak, and sent the hello world requests, the
  requests that measured Muru's share of the response, and the comparison
  with connections kept open. It kept its connections open, except where a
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

Requests a second counts the requests that were answered 200, and response
times are of those alone. Every request was answered 200, except where a page
sends a server more than it can serve and says so.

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
