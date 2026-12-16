# Free threading

Python comes in two builds. The usual one has a lock, the GIL, that lets
one thread of a process run Python at a time. The free-threaded build,
named with a `t` as in 3.14t and 3.15t, has no such lock, so the threads
of one process run Python at the same time.

Muru runs on both, and the same application code runs on both. This page
says what the free-threaded build changes for a web application, what it
costs, how to set `processes` and `threads` on it, and when to stay with
the usual build.

## The difference in brief

**With the GIL**, threads help a worker that waits and not one that
computes. A thread waiting on a database lets another run, so 4 threads
can wait on 4 queries. Four threads that all compute take turns, and the
worker uses one core between them. Computing on more cores takes more
processes.

**Without the GIL**, the threads of one worker compute at the same time,
and a worker can use as many cores as it has threads with work to do.
How well it uses them depends on the code. Threads that work on objects
of their own run beside each other freely. Threads that use the same
objects and locks slow each other down, and a web framework has many of
both.

A free-threaded build does not make a single request faster. A request
runs on one thread on either build, and that thread is as fast or a
little slower without the GIL. What changes is how many requests one
process can work on at once.

| | With the GIL | Free-threaded |
| --- | --- | --- |
| Threads of one worker that compute | take turns on one core | run at the same time, a core each |
| Threads of one worker that wait | wait at the same time | wait at the same time |
| To use every core | a process for each core | one process or several, as far as the code lets its threads run side by side |
| Memory of one process | less | more |
| An ASGI worker's event loop | one, on one core | one, on one core |

## Whether it suits an application

### What it suits

- **Views that compute in code of their own.** Work on a request's own
  data, in Python or in an extension that supports the build, runs on
  every core from one process. See [Handlers that
  compute](#handlers-that-compute).

- **Event streams and WebSockets beside views that compute.** The event
  loop does not have to wait for the GIL while a view computes, so events
  go out on time without a worker group of their own. See [ASGI on a
  free-threaded build](#asgi-on-a-free-threaded-build).

- **ASGI applications with synchronous views that compute.** The threads
  that run those views no longer take turns with each other or with the
  loop.

- **Applications that hold a lot of data in each process.** A cache or a
  model that each process would load for itself is held once by one
  process of many threads.

### Where it changes little

- **Views that mostly wait.** Waiting threads let go of the GIL, so they
  were never held up by it.

- **ASGI handlers that compute on the event loop.** Each worker has one
  event loop, on one thread, so its handlers still take turns.

### What can go wrong

- **The threads may hold each other up.** A page rendered by Django
  gained much less from more threads than a plain loop did, and lost part
  of the gain again past 4 threads. [A framework's
  page](#a-frameworks-page) has the figures. Measure your own application
  before you give one process all the work.

- **An extension module can turn the GIL back on.** A compiled module
  that does not declare itself safe without the GIL turns it on for the
  whole process when it is imported. The application still works, but
  its threads take turns again, and one process sized for many cores
  uses one. [Checking that the GIL is off](#checking-that-the-gil-is-off)
  says how to tell.

- **A package may have no build for it.** A compiled package needs a
  wheel for the free-threaded build, or a compiler on the machine.
  `grpcio` has no such wheel, so a [gRPC mount](howto/grpc.md) does not
  run on it.

- **Code that relied on the GIL by accident.** An application that was
  already correct with several threads stays correct. One that updates
  shared objects without a lock, and was rarely caught out, is caught
  out more often when its threads really run at the same time.

- **More fails together.** A crash, a leak or a worker replaced for a
  request that hangs takes down every request in the process. With one
  process that is every request there is.

## What one thread costs

The free-threaded build does extra work to keep each object safe to
share, and one thread pays for it without gaining anything. This is the
price of the build before any of its benefit, and how much it is depends
on what the code does.

Here one process of one thread did five kinds of work, each as fast as
it could. The last column is the change in requests a second from 3.15
to 3.15t:

| One process of one thread, requests a second | 3.15 | 3.15t | Change |
| --- | --- | --- | --- |
| A 14 byte response | 11,463 | 11,604 | +1% |
| A plain loop of 2 ms | 491 | 474 | -4% |
| Making, sorting and dropping 3,000 objects | 1,623 | 1,621 | none |
| Encoding and decoding JSON | 679 | 600 | -12% |
| A Django page with a table of 100 rows | 311 | 274 | -12% |

Most of what a view does cost little or nothing more. JSON and the
Django page, which are closer to what real views do, served an eighth
fewer requests.

## Processes or threads

The same 16 threads can be one process of 16, 8 processes of 2, or
anything between. With the GIL the split decides how many cores the
application can use. These measurements take one total, spread it four
ways, and compare the two builds. The servers had 6 CPUs.

The first three handlers compute in a plain loop and touch nothing that
another thread uses. They show the most that the free-threaded build can
give. [Threads that share objects](#threads-that-share-objects) and [a
framework's page](#a-frameworks-page) come after them, and are closer to
a real application.

```{image} images/performance/free-split-peak.svg
:alt: Peak requests a second for three handlers, for 16 threads split into 1, 2, 4 and 8 processes, with the GIL and free-threaded
:width: 100%
```

### Handlers that compute

Each request computes for 2 ms and waits for nothing. This is where the
GIL matters most:

| Requests a second, peak, 2 ms of Python | 1 process of 16 threads | 2 of 8 | 4 of 4 | 8 of 2 |
| --- | --- | --- | --- | --- |
| 3.15 | 500 | 904 | 1,544 | 1,792 |
| 3.15t | 1,829 | 1,751 | 1,690 | 1,898 |

- **One process served 3.7 times as many requests without the GIL.**
  With it, the 16 threads had one core between them.

- **The split hardly mattered without the GIL.** One free-threaded
  process served as many requests as 8 processes with the GIL.

- **Eight processes served about the same on either build.** Each
  process has its own GIL, so there was little left to remove.

A peak says how much a server can do. What a visitor notices is the
response time at an ordinary load. The next table sends every split the
same 1,344 requests a second, which is three quarters of what 8
processes with the GIL could serve:

| 90th percentile at 1,344 requests a second, ms | 1 process of 16 threads | 2 of 8 | 4 of 4 | 8 of 2 |
| --- | --- | --- | --- | --- |
| 3.15 | cannot serve it | cannot serve it | 3.2 | 3.8 |
| 3.15t | 2.9 | 3.2 | 3.8 | 3.7 |

Where the table says a split cannot serve the load, requests arrived
faster than it could answer them, so the queue grew for as long as they
were sent. Where the load could be served, the two builds answered in
about the same time.

### Handlers that wait

Each request computes for 2 ms and then waits for 20 ms, as a view that
queries a database does:

| Requests a second, peak, 2 ms of Python and a 20 ms wait | 1 process of 16 threads | 2 of 8 | 4 of 4 | 8 of 2 |
| --- | --- | --- | --- | --- |
| 3.15 | 498 | 696 | 696 | 694 |
| 3.15t | 699 | 697 | 692 | 697 |

Sixteen threads that each spend about 22 ms on a request can serve about
700 a second, and every arrangement but one did. The one that fell short
was a single process with the GIL. At 2 ms of Python a request, one core
can serve no more than 500 a second, however many threads are waiting.
With 2 processes or more, the build made no difference.

### Handlers that compute and wait

Most views do some of each. Here a request computes for 10 ms and waits
for 20 ms:

| Requests a second, peak, 10 ms of Python and a 20 ms wait | 1 process of 16 threads | 2 of 8 | 4 of 4 | 8 of 2 |
| --- | --- | --- | --- | --- |
| 3.15 | 98 | 176 | 294 | 355 |
| 3.15t | 342 | 325 | 310 | 356 |

The next table sends every split 266 requests a second, three quarters
of what 8 processes with the GIL could serve. A request with nothing in
its way takes 30 ms:

| 90th percentile at 266 requests a second, ms | 1 process of 16 threads | 2 of 8 | 4 of 4 | 8 of 2 |
| --- | --- | --- | --- | --- |
| 3.15 | cannot serve it | cannot serve it | 65 | 46 |
| 3.15t | 33 | 36 | 35 | 37 |

With the GIL, requests waited for each other's turns even where the
server kept up. Without it, every split answered nine requests in ten in
little more than the 30 ms that the work takes.

### Threads that share objects

The handlers above compute with numbers of their own. Real code also
reads objects that every thread uses: settings, a cache, a compiled
template. Python counts the references to each object, and threads that
use the same object at the same moment have to take turns updating its
count. A lock in the application or in a library makes them take turns
for longer.

Here one free-threaded process was given 1, 2, 4 and 6 threads, and did
five kinds of work. The figure is how many times as many requests it
served as with one thread, so with 4 threads the best possible is 4:

```{image} images/performance/free-thread-scaling.svg
:alt: How many times as many requests one free-threaded process serves with 2, 4 and 6 threads as with one, for five kinds of work
:width: 100%
```

| One free-threaded process, requests served compared with 1 thread | 2 threads | 4 threads | 6 threads |
| --- | --- | --- | --- |
| A plain loop | 2.0 | 3.5 | 3.4 |
| Reading 1,000 objects the thread made itself | 1.9 | 3.3 | 3.5 |
| Reading 1,000 objects that every thread reads | 1.8 | 3.1 | 3.1 |
| Computing, and taking a shared lock 100 times | 1.8 | 3.2 | 3.0 |
| Rendering a Django page | 1.6 | 2.4 | 1.7 |

- **Simple sharing cost little.** Reading the same 1,000 objects from
  every thread, or holding a lock for a moment 100 times in a request,
  took a tenth or less off what 4 threads served.

- **The Django page was different.** Four threads served 2.4 times what
  one did, and 6 threads served fewer requests than 4. Each request took
  3.6 ms of CPU on one thread, 5.6 ms among 4 and 9.5 ms among 6.

- **No work gained much past 4 threads here.** The computer has 4 fast
  cores, and the rest are slower, so the fifth and sixth threads had less
  to add on this machine than they may have on a server.

### A framework's page

The Django page is a table of 100 orders, rendered from a template with
the filters that format a date, a number and a title. The site has
Django's admin installed and the usual middleware. No request used a
database.

```{image} images/performance/free-django.svg
:alt: Peak requests a second for a Django page, and the memory of the Python processes, for 16 threads split into 1, 2, 4 and 8 processes, with the GIL and free-threaded
:width: 100%
```

| The Django page, requests a second, peak | 1 process of 16 threads | 2 of 8 | 4 of 4 | 8 of 2 |
| --- | --- | --- | --- | --- |
| 3.15 | 312 | 608 | 1,178 | 1,404 |
| 3.15t | 446 | 732 | 934 | 1,186 |

- **One free-threaded process served a third of what 8 processes with
  the GIL did.** For the plain loop, it served as many.

- **From 4 processes up, the build with the GIL served more.** Each of
  its processes has few threads competing for the GIL, and its Python is
  a little faster.

- **On the free-threaded build, more processes still helped.** Eight
  processes of 2 threads served 2.7 times what one process of 16 did.

The threads were held up by what the framework shares between them, and
not by anything in the view. Two things were found:

- **A lock that every thread takes.** Django keeps the current language
  in an object from the `asgiref` package, which takes a lock each time
  it is read, and the filters that format dates and numbers read it for
  each value. As a test, the same page was rendered outside a server
  with that lock taken out. Four threads then rendered 3.2 times what one
  did, where they had rendered 2.4 times with the lock.

- **The compiled template.** Every thread walks the same template
  objects, and the reference counts of those few objects are updated by
  every thread at once.

Other frameworks and templates share different things, so this is a
reason to measure, and not a figure to expect. Later versions of the
packages may do better too: these were Django 6.1.4 and `asgiref`
3.13.0.

### Memory

This is the memory that the host and the workers held after 20 seconds
of requests for the Django page. Memory shared between processes is
counted once:

| Memory of the Python processes, MB | 1 process of 16 threads | 2 of 8 | 4 of 4 | 8 of 2 |
| --- | --- | --- | --- | --- |
| 3.15 | 93 | 106 | 132 | 181 |
| 3.15t | 155 | 199 | 274 | 427 |

- **The free-threaded build used more memory for the same processes.**
  It was two thirds more for one process, and more than twice as much for
  8.

- **Each extra process cost more.** Going from 4 processes to 8 added
  about 12 MB for each one with the GIL, and 38 MB without it. Muru forks
  its workers from a host that has imported the application, and what was
  imported stays shared until something writes to it. Less of it stayed
  shared on the free-threaded build.

- **One free-threaded process did not save memory here.** It held 155 MB
  and served 446 requests a second. Four processes with the GIL held
  132 MB and served 1,178.

The sum comes out differently for an application where each process loads
a lot of data for itself. With 1 GB of data in each process, 4 processes
hold 4 GB of it and one process holds 1 GB, which is far more than the
build's own memory adds. If the data is loaded when the application is
imported, though, [preload](how-it-works/preload.md) already shares much
of it between processes.

## Requests of uneven cost

Two requests in 100 that take far longer than the rest hold up the
others. [Performance](performance.md#requests-of-uneven-cost) measures
how servers differ in that. With the GIL, a fast request given to a
worker that is running a slow one takes turns with it. Without the GIL
it has a core of its own.

These are the requests of that page: each computes for 1 ms, and 2 in
100 compute for 50 ms more. They were sent at half, three quarters and
nine tenths of what 4 processes of 4 threads with the GIL could serve:

```{image} images/performance/free-uneven-p90.svg
:alt: 90th percentile response time at 50, 75 and 90 percent load when 2 requests in 100 are slow, with the GIL and free-threaded
:width: 100%
```

| 90th percentile, ms | 50% load | 75% load | 90% load |
| --- | --- | --- | --- |
| 3.15, 4 processes of 4 threads | 1.4 | 6.6 | 17 |
| 3.15t, 4 processes of 4 threads | 1.3 | 2.7 | 5.1 |
| 3.15t, 1 process of 16 threads | 1.2 | 2.6 | 5.4 |
| 3.15, 1 process of 16 threads | cannot serve it | cannot serve it | cannot serve it |

At half load the two builds were alike, since a fast request seldom met
a slow one. At nine tenths load, nine requests in ten were answered in 5
ms without the GIL, and in 17 ms with it. One free-threaded process did
as well as four.

The [request phases](howto/metrics.md#reading-the-phases) show where the
time went. With the GIL, a request waited on average 0.2 ms for it at
half load, 0.8 ms at three quarters and 1.8 ms at nine tenths, before
its handler was called. On the free-threaded build that wait is always
0.

These requests compute in a plain loop. A view whose threads hold each
other up, as the Django page's do, gains less.

## ASGI on a free-threaded build

An ASGI worker runs its handlers on one event loop, on one thread. They
took turns on that loop with the GIL, and they take turns without it.
What changes is everything beside the loop: synchronous code on threads,
and how soon the loop gets to run while those threads compute.

### Synchronous code on threads

A `def` view in Starlette or FastAPI, or a call through
`asyncio.to_thread`, runs on the worker's `sync_threads`. Here the
requests of uneven cost above were served by ASGI workers in two ways:
computed on the event loop, and computed through `asyncio.to_thread`.
There were 16 `sync_threads` in all, however many workers there were:

| Requests a second, peak | 3.15 | 3.15t |
| --- | --- | --- |
| 1 worker, on the event loop | 498 | 483 |
| 1 worker, through `to_thread` | 493 | 1,651 |
| 4 workers, on the event loop | 1,684 | 1,703 |
| 4 workers, through `to_thread` | 1,533 | 1,761 |

The next table has the response times at three quarters of what the event
loops with the GIL could serve, which was 373 requests a second for 1
worker and 1,263 for 4:

| 90th percentile at 75% load, ms | 3.15 | 3.15t |
| --- | --- | --- |
| 1 worker, on the event loop | 101 | 101 |
| 1 worker, through `to_thread` | 83 | 1.6 |
| 4 workers, on the event loop | 17 | 28 |
| 4 workers, through `to_thread` | 29 | 7.1 |

- **On the event loop, the build made no difference.** The figures for 4
  workers differ by less than one start of the same server differed from
  the next. More cores take more `processes` on either build.

- **On threads, one worker served 3.3 times as many requests.** With the
  GIL, moving the work to threads gained nothing, since the threads took
  turns with each other and with the loop.

### Streams beside views that compute

With the GIL, a thread that computes holds up the event loop of its
worker, so the events of open streams go out late. [WSGI vs
ASGI](wsgi-vs-asgi.md#cpu-views-beside-long-lived-streams-measured)
measures this, and finds that only a worker group for the streams keeps
them on time. The same measurement was made on each build: 2,000 open
event streams, each sent one event a second, beside the views of uneven
cost.

The figure is the 99th percentile of how late an event reached the
client, so one event in a hundred was later than this:

```{image} images/performance/free-stream-lateness.svg
:alt: 99th percentile of how late events reached 2,000 open streams, for four arrangements, with no load and at 50, 75 and 90 percent load, with the GIL and free-threaded
:width: 100%
```

With the GIL:

| How late events arrived on 3.15, 99th percentile, ms | No load | 50% load | 75% load | 90% load |
| --- | --- | --- | --- | --- |
| Muru WSGI, streams handed to ASGI | 1.8 | 29 | 64 | 103 |
| Muru ASGI, CPU through `to_thread` | 1.8 | 9.3 | 35 | 68 |
| Muru ASGI, CPU handed to WSGI | 1.9 | 13 | 33 | 41 |
| Muru WSGI, streams in a worker group | 1.9 | 1.3 | 2.3 | 2.9 |

Free-threaded:

| How late events arrived on 3.15t, 99th percentile, ms | No load | 50% load | 75% load | 90% load |
| --- | --- | --- | --- | --- |
| Muru WSGI, streams handed to ASGI | 2.0 | 1.8 | 4.3 | 6.3 |
| Muru ASGI, CPU through `to_thread` | 2.0 | 1.9 | 6.9 | 11 |
| Muru ASGI, CPU handed to WSGI | 1.8 | 2.4 | 5.9 | 13 |
| Muru WSGI, streams in a worker group | 1.9 | 2.0 | 5.1 | 6.3 |

- **Without the GIL, events were close to on time however they were
  served.** At three quarters load, one event in a hundred was 4 to 7 ms
  late, where it had been 33 to 64 ms in the arrangements that share
  their workers with the views.

- **A worker group is no longer needed for that.** It kept events on time
  with the GIL, and on the free-threaded build it did no better than
  handing the streams to ASGI in the same workers. The lateness that is
  left is probably from the threads and the loops wanting the same
  cores.

The views beside the streams gained too. At three quarters load the 90th
percentile of the views was 60 ms with the GIL where WSGI workers also
held the streams, and 3.7 ms without it.

## Granian on a free-threaded build

Granian also publishes builds for free-threaded Python, and calls its
support for it beta. It works differently there. With the GIL, Granian's
`--workers` are processes. On a free-threaded build they are threads of
one process, so an application always runs in a single process however
many workers are asked for. Muru's `processes` and `threads` mean the
same on both builds.

Each server had 4 workers here, and the WSGI servers had 4 threads in
each. Muru was also run as 1 process of 16 threads, which is the closer
match for Granian on the free-threaded build. The requests are those of
uneven cost, sent at half and three quarters of what Muru's WSGI workers
with the GIL could serve:

```{image} images/performance/free-servers-p90.svg
:alt: 90th percentile response time at 50 and 75 percent load when 2 requests in 100 are slow, for Muru and Granian, with the GIL and free-threaded
:width: 100%
```

With the GIL:

| 90th percentile on 3.15, ms | 50% load | 75% load |
| --- | --- | --- |
| Muru WSGI, 4 processes of 4 threads | 1.4 | 9.9 |
| Granian WSGI | 6.6 | 17 |
| Muru ASGI | 1.4 | 6.2 |
| Granian ASGI | 40 | 76 |

Free-threaded:

| 90th percentile on 3.15t, ms | 50% load | 75% load |
| --- | --- | --- |
| Muru WSGI, 4 processes of 4 threads | 1.5 | 3.1 |
| Muru WSGI, 1 process of 16 threads | 1.3 | 3.4 |
| Granian WSGI | 1.1 | 2.8 |
| Muru ASGI | 1.5 | 11 |
| Granian ASGI | 28 | 71 |

- **For WSGI, the two servers were alike on the free-threaded build.**
  With the GIL, Granian's fast requests were held up more, because a
  connection stays with the process that accepted it, busy or not.
  Without the GIL its workers are threads of one process, and a fast
  request no longer takes turns with a slow one.

- **For ASGI, neither server gained much.** Both compute on event loops
  here, and a loop runs one handler at a time on either build. The three
  starts of Muru ASGI at three quarters load were 8, 11 and 60 ms on
  3.15t, so its 11 ms is not a sign that the build made it slower.

The peak for a 14 byte response, over 64 connections kept open, measures
the servers and not the application:

| Requests a second, peak, 14 byte response | 3.15 | 3.15t |
| --- | --- | --- |
| Muru WSGI, 4 processes of 4 threads | 61,556 | 64,191 |
| Muru WSGI, 1 process of 16 threads | 48,348 | 76,796 |
| Granian WSGI | 239,592 | 330,777 |
| Muru ASGI | 56,221 | 43,874 |
| Granian ASGI | 216,386 | 170,248 |

[Performance](performance.md#when-that-cost-matters) says why Granian's
peak is higher, and when it matters.

This is what each held after those runs, for an application that holds
almost nothing itself. Muru's edge, a process of its own, is counted
apart. Granian has no such process:

| Memory, MB | Python processes, 3.15 | Edge, 3.15 | Python processes, 3.15t | Edge, 3.15t |
| --- | --- | --- | --- | --- |
| Muru WSGI, 4 processes of 4 threads | 76 | 23 | 115 | 23 |
| Muru WSGI, 1 process of 16 threads | 63 | not comparable | 80 | 21 |
| Granian WSGI | 112 | none | 70 | none |
| Muru ASGI | 86 | 23 | 142 | 25 |
| Granian ASGI | 110 | none | 61 | none |

One process with the GIL could not serve the load, so its edge held a
queue of waiting requests, and its memory says nothing about an ordinary
day.

## Choosing

| The application | Build | Start from |
| --- | --- | --- |
| Views that mostly wait on databases and services | with the GIL | `threads = 4`, and `processes` for the cores |
| Views that render large pages or do other heavy work in a framework | with the GIL | few `threads`, and `processes` for the cores |
| Views that compute on data of their own | either; free-threaded for fewer processes | with the GIL, `threads = 1` and `processes` for the cores; free-threaded, 2 `processes`, and `threads` for the cores |
| A large amount of data loaded by each process | free-threaded, if its threads run side by side | 1 or 2 `processes`, and `threads` for the cores |
| Streams or WebSockets beside views that compute | free-threaded, or with the GIL and a worker group for the streams | `handoff = "asgi"` |
| ASGI with synchronous views that compute | free-threaded | 2 `processes`, and `sync_threads` for the cores |
| ASGI handlers that compute on the loop | either | more `processes` |
| Packages with no free-threaded build, or that turn the GIL on | with the GIL | as [WSGI vs ASGI](wsgi-vs-asgi.md#choosing) says |

When in doubt, stay with the build that has the GIL. For the Django page
it served more requests in less memory, and packages need no special
build for it.

On a free-threaded build, start from the `processes` and `threads` that
the application has with the GIL, and then halve the processes and
double the threads for as long as it serves as much. The plain loop
could go down to one process that way. The Django page served less at
each step.

Run at least 2 processes where you can. If a worker crashes or is
replaced, the other goes on serving.

## Running on a free-threaded build

Ask for the build by its `t`, in the project's `pyproject.toml`:

```toml
[tool.muru]
python = "3.15t"
processes = 2
threads = 8
```

or with `--python 3.15t` on the command line. A version without the `t`
always means the build with the GIL.
[Interpreters and environments](howto/interpreters.md) says how the
interpreter is found and the environment built.

Set `threads` as well. It is 4 unless set, on either build, and a worker
of 4 threads computes on 4 cores at most.

### Checking that the GIL is off

`muructl debug inspect` says for each worker whether it runs
free-threaded. A worker on 3.15t that is not described so has had the
GIL turned on by a module it imported.

The other sign is the GIL wait. A free-threaded worker never reports
`muru_gil_wait_seconds`, and the GIL/LAG column of
`muructl status --processes` shows none for it. A wait shown there means
the GIL is on.

### Checking that the threads run side by side

Threads that hold each other up have no wait of their own in Muru's
metrics. What shows is the CPU time of a request: it rises as more
requests are in progress, although each does the same work. The Django
page took 3.6 ms of CPU on one thread and 9.5 ms among 6.

To find how many threads are worth having, send the application the same
requests with `threads` at 1, 2, 4 and more, and stop where the requests
served stop rising.

### Comparing the two builds

Serve the same code on both, as two releases, and send part of the
traffic to each. [Rollouts](howto/rollouts.md) describes how, and the
response times, errors and memory of each release can then be compared
on your own requests.

## Where the figures come from

The figures on this page are from the same machine as those of
[Performance](performance.md#where-the-figures-come-from): a Linux
virtual machine of 8 CPUs on a Mac mini M4, with the servers on 6 of
them and the load generators on the other 2. Muru was version 0.1.0a48
under the daemon, and Granian was 2.8.10. Both builds of Python were
3.15.3, with the same versions of every package.

Every figure is the middle one of three. Each server was started three
times, and the starts went round the servers in turn, since one start of
the same server can run Python much slower than the next on this
computer. Each measurement lasted 10 to 20 seconds.

The peaks were measured over connections kept open: 16 for one process
of one thread, 32 for ASGI, and 64 for the rest. The response times were
measured with visits that arrive at a steady rate, where each connection
carries two requests and is then closed. Memory is the proportional set
size that Linux reports, which divides each shared page among the
processes that share it.

Every request was answered 200, except where a table says that a server
cannot serve the load. There the requests that had waited 5 seconds in
Muru's queue were answered 503.

These are the limits of what was measured:

- The handlers that compute, apart from the Django page, are small loops
  written for the purpose. The Django page is one page of one framework,
  and uses no database.

- The processes were measured after seconds of work, and not days. Memory
  that grows with time does not show.

- The virtual machine's CPUs are not all of one speed. A server with 8
  or more cores alike may gain more from 6 threads and up than this one
  did.

The applications, the script that ran the measurements and the script
that drew the charts are in the `bench/pages` directory of Muru's
source.
