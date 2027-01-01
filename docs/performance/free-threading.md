# Free threading: performance without the GIL

Python comes in two builds. The usual one has a lock, the GIL, that lets
one thread of a process run Python at a time. The free-threaded build,
named with a `t` as in 3.14t and 3.15t, has no such lock, so the threads
of one process run Python at the same time.

Muru runs on both, and the same application code runs on both. This page
says what the free-threaded build changes for a web application, what it
costs, how to set `processes` and `threads` on it, and when to stay with
the usual build.

It is also about where threads stop helping. Taking the GIL away does not
make an application run on every core. It uncovers whatever its threads
have to take turns for next: the objects they share, the locks they hold,
or the one event loop of a worker. The measurements bring these out one at
a time, so that you can look for them in your own application.

The peaks here belong to a machine that gave the servers 6 cores. How the
figures change from one column to the next says more than how high they are.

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
| What limits a process that computes | one core, whatever the threads do | the cores, or what its threads [share](#threads-that-share-objects) and [lock](#how-long-a-lock-is-held) |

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
  gained much less from more threads than a plain loop did. [A framework's
  page](#a-frameworks-page) has the figures. Measure your own application
  before you give one process all the work.

- **A lock that is held for long becomes the limit.** With the GIL,
  threads that compute take turns anyway, so nobody notices a lock around a
  slow piece of work. Without it, that lock is what makes them take turns.
  [How long a lock is held](#how-long-a-lock-is-held) measures it.

- **An extension module can turn the GIL back on.** A compiled module
  that does not declare itself safe without the GIL turns it on for the
  whole process when it is imported. The application still works, but
  its threads take turns again, and one process sized for many cores
  uses one. [Checking that the GIL is off](#checking-that-the-gil-is-off)
  says how to tell.

- **A package may have no build for it.** A compiled package needs a
  wheel for the free-threaded build, or a compiler on the machine.
  `grpcio` has no such wheel, so a [gRPC mount](../howto/grpc.md) does not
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

| One process of one thread, requests a second (higher is better) | 3.15 | 3.15t | Change |
| --- | --- | --- | --- |
| A 14 byte response | 14,251 | 14,282 | +0% |
| A plain loop of 2 ms | 437 | 401 | -8% |
| Making, sorting and dropping 3,000 objects | 818 | 793 | -3% |
| Encoding and decoding JSON | 357 | 323 | -9% |
| A Django page with a table of 100 rows | 97 | 81 | -17% |

Making objects and answering a small request cost little more. The rest served
a tenth or so fewer requests, and the Django page, which is closest to what
real views do, 17% fewer.

## Processes or threads

The same 16 threads can be one process of 16, 8 processes of 2, or
anything between. With the GIL the split decides how many cores the
application can use. These measurements take one total, spread it four
ways, and compare the two builds. The servers had 6 CPUs.

The three handlers compute in a plain loop and touch nothing that another
thread uses, so they show the most that the free-threaded build can give.
[Where threads hold each other up](#where-threads-hold-each-other-up) comes
after them, and is closer to a real application.

```{image} ../images/performance/free-split-peak.svg
:alt: Peak requests a second for three handlers, for 16 threads split into 1, 2, 4 and 8 processes, with the GIL and free-threaded
:width: 100%
```

### Handlers that compute

Each request computes for 2 ms and waits for nothing. This is where the
GIL matters most:

| Requests a second, peak, 2 ms of Python (higher is better) | 1 process of 16 threads | 2 of 8 | 4 of 4 | 8 of 2 |
| --- | --- | --- | --- | --- |
| 3.15 | 485 | 969 | 1,923 | 2,677 |
| 3.15t | 2,433 | 2,467 | 2,461 | 2,472 |

- **One process served 5 times as many requests without the GIL.** With it,
  the 16 threads had one core between them.

- **The split hardly mattered without the GIL.** One free-threaded
  process served 9 in 10 of what 8 processes with the GIL did, and so did
  every other split.

- **With 8 processes, the build with the GIL served 8% more.** Each process
  has its own GIL, so there was little left to remove, and its Python is a
  little faster.

A peak says how much a server can do. What a visitor notices is the response
time at an ordinary load. The next table sends every split the same 2,013
requests a second, which is three quarters of what 8 processes with the GIL
could serve. The figure is p90, the 90th percentile of the response time: 9 in
10 requests were answered within it:

| p90 at 2,013 requests a second, ms (lower is better) | 1 process of 16 threads | 2 of 8 | 4 of 4 | 8 of 2 |
| --- | --- | --- | --- | --- |
| 3.15 | refused 74% | refused 48% | 276 | 2.7 |
| 3.15t | 4.8 | 4.7 | 4.3 | 4.0 |

Where the table says that a split refused requests, more arrived than it could
answer. Muru answered as many as the split can serve, half of them after
about a second, and [refused the rest with a 503](overload.md). A server that
takes them all in lets the queue grow instead, for as long as they are sent.
Four processes with the GIL could only just not keep up, at a peak of 1,923 a
second. Where the load could be served, the two builds differed in p90 by no
more than 1.5 ms.

### Handlers that wait

Each request computes for 2 ms and then waits for 20 ms, as a view that
queries a database does:

| Requests a second, peak, 2 ms of Python and a 20 ms wait (higher is better) | 1 process of 16 threads | 2 of 8 | 4 of 4 | 8 of 2 |
| --- | --- | --- | --- | --- |
| 3.15 | 473 | 718 | 705 | 705 |
| 3.15t | 699 | 699 | 699 | 699 |

Sixteen threads that each spend about 22 ms on a request can serve about
700 a second, and every arrangement but one did. The one that fell short
was a single process with the GIL. At over 2 ms of CPU a request, one core
can serve no more than about 480 a second, however many threads are
waiting. With 2 processes or more, the build made no difference.

### Handlers that compute and wait

Most views do some of each. Here a request computes for 10 ms and waits
for 20 ms:

| Requests a second, peak, 10 ms of Python and a 20 ms wait (higher is better) | 1 process of 16 threads | 2 of 8 | 4 of 4 | 8 of 2 |
| --- | --- | --- | --- | --- |
| 3.15 | 96 | 195 | 387 | 509 |
| 3.15t | 471 | 477 | 481 | 480 |

The next table sends every split 387 requests a second, three quarters of what
8 processes with the GIL could serve. A request with nothing in its way takes
about 31 ms:

| p90 at 387 requests a second, ms (lower is better) | 1 process of 16 threads | 2 of 8 | 4 of 4 | 8 of 2 |
| --- | --- | --- | --- | --- |
| 3.15 | refused 73% | refused 45% | 43 | 31 |
| 3.15t | 35 | 34 | 34 | 34 |

With 8 processes the build with the GIL was as quick as the work allows. With
4 it was at the edge of what it could serve, and requests waited for each
other's turns. Without the GIL, p90 was within 35 ms on every split.

## Where threads hold each other up

Without the GIL, a process is limited by what its threads still have to
take turns for. Three cases follow: objects that every thread uses, a lock
held for longer and longer, and a page from a real framework, which has
both.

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

```{image} ../images/performance/free-thread-scaling.svg
:alt: How many times as many requests one free-threaded process serves with 2, 4 and 6 threads as with one, for five kinds of work
:width: 100%
```

| One free-threaded process, requests served compared with 1 thread (higher is better) | 2 threads | 4 threads | 6 threads |
| --- | --- | --- | --- |
| A plain loop | 2.2 | 4.2 | 5.0 |
| Reading 1,000 objects the thread made itself | 2.0 | 4.0 | 4.5 |
| Reading 1,000 objects that every thread reads | 1.7 | 2.3 | 2.7 |
| Computing, and taking a shared lock 100 times | 2.0 | 3.9 | 4.6 |
| Rendering a Django page | 1.6 | 2.6 | 3.4 |

- **Threads that share nothing gained a full core each up to 4.** Past that, 6
  threads served 4.5 to 5.0 times what one did. The servers had 6 cores, and
  Muru's edge needs some of them too.

- **Reading the same objects cost much more than reading separate ones.** With
  4 threads reading the same 1,000 objects, the process served 2.3 times what
  one thread did, and with 6 hardly more. Reading objects of their own, 4
  threads served 4.0 times. The work is the same, but each request took 2.2 ms
  of CPU among 4 threads instead of 1.3 ms alone, since the threads kept
  taking the objects' reference counts from each other.

- **A lock held for a moment cost little.** Taking a shared lock 100 times
  in a request, each time for one update of a dictionary, took a tenth off
  what 4 threads served.

- **The Django page was held up as much as the shared objects.** Four threads
  served 2.6 times what one did, and six 3.4 times. Each request took 12 ms of
  CPU on one thread, 18 ms among 4 and 21 ms among 6.

### How long a lock is held

A lock lets one thread through at a time. Where threads sharing objects
make each request dearer, a lock puts a ceiling on the whole process, and
no number of threads or cores lifts it:

> requests a second, at most = 1,000 ÷ the milliseconds each request holds
> the lock

A lock held for 5 ms in every request limits a process to 200 requests a
second. Held for 0.1 ms, the limit is 10,000. Such locks are found around
rebuilding a cache, around a library that is not safe to call from several
threads, and in code that was made safe for threads by locking all of it.

Here each request computed for 10 ms in all, and held a lock shared by the
threads of its process for 0, 0.1, 1 or 5 ms of them. Every case does the
same work, so what differs is the lock:

```{image} ../images/performance/free-locks.svg
:alt: Peak requests a second for a handler that computes for 10 ms, by how long it holds a shared lock, for 16 threads split into 1, 2, 4 and 8 processes, with the GIL and free-threaded
:width: 100%
```

| Requests a second, peak, 10 ms of Python (higher is better) | 1 process of 16 threads | 2 of 8 | 4 of 4 | 8 of 2 |
| --- | --- | --- | --- | --- |
| 3.15t, no lock | 528 | 528 | 528 | 527 |
| 3.15t, held for 0.1 ms | 522 | 525 | 528 | 526 |
| 3.15t, held for 1 ms | 491 | 517 | 524 | 527 |
| 3.15t, held for 5 ms | 177 | 357 | 503 | 525 |
| 3.15, no lock | 97 | 194 | 390 | 569 |
| 3.15, held for 0.1 ms | 95 | 194 | 389 | 572 |
| 3.15, held for 1 ms | 94 | 193 | 389 | 572 |
| 3.15, held for 5 ms | 95 | 193 | 389 | 573 |

- **A lock held for 1 ms or less mattered little.** At 0.1 ms it made no
  difference, and at 1 ms, a tenth of the request, one process of 16
  threads served 7% less.

- **Held for 5 ms, half the request, it took two thirds of what one process
  served.** 177 requests a second is close to the ceiling of 200. The other
  threads were waiting for the lock, and the cores were idle.

- **More processes lifted the ceiling, since each has a lock of its own.** Two
  served 357 requests a second, close to two ceilings of 200. With 4 the
  ceiling was above what the cores could do, and with 8 the lock made no
  difference.

- **With the GIL the lock changed nothing.** Threads that compute take
  turns already, and holding a lock as well makes them wait no longer. So
  an application can carry a costly lock for years, and show it only when
  it moves to a free-threaded build.

The ceiling shows only near it. At 60 requests a second, which every case
could serve, p90 was about 13 ms on 3.15t and 12 ms on 3.15, whatever the lock
and the split.

A request that also waits lets each process serve more, so it meets the
ceiling sooner. Here each request computed for 3 ms and waited for 7 ms,
and held the lock only while computing:

| Requests a second, peak, 3 ms of Python and a 7 ms wait (higher is better) | 1 process of 16 threads | 2 of 8 | 4 of 4 | 8 of 2 |
| --- | --- | --- | --- | --- |
| 3.15t, no lock | 1,381 | 1,396 | 1,404 | 1,404 |
| 3.15t, held for 0.1 ms | 1,361 | 1,387 | 1,403 | 1,403 |
| 3.15t, held for 1 ms | 885 | 1,359 | 1,393 | 1,398 |
| 3.15, no lock | 319 | 641 | 1,253 | 1,456 |
| 3.15, held for 0.1 ms | 319 | 641 | 1,251 | 1,457 |
| 3.15, held for 1 ms | 319 | 642 | 1,252 | 1,455 |

One free-threaded process stopped at 885 requests a second when the lock was
held for 1 ms, where it served 1,381 with no lock. With the GIL one process
served 319 either way, the most that one core computes.

**Waiting while holding a lock is worse, and it is so on both builds.** In
the last case the request waited for 4.5 of its 7 ms with the lock held, so
it held it for 5 ms in all. A thread that waits lets go of the GIL but not
of the lock:

| Requests a second, peak, a wait of 4.5 ms with the lock held (higher is better) | 1 process of 16 threads | 2 of 8 | 4 of 4 | 8 of 2 |
| --- | --- | --- | --- | --- |
| 3.15t | 191 | 388 | 775 | 1,354 |
| 3.15 | 173 | 377 | 755 | 1,391 |

One process then served fewer than 200 requests a second on either build,
with the cores nearly idle. A query or a call to another service made with a
lock held does the same.

What to do about a lock:

- **Work out its ceiling** from how long it is held, and compare it with the
  requests a second each process has to serve. A lock held for a tenth of
  a request's CPU time or less is seldom the limit.

- **Hold it for less.** Compute the new value first, and take the lock only
  to put it in place. Never wait on a database or a service with it held.

- **Split the threads between more processes,** which gives each lock less
  to do.

A lock covers one process. It does not protect a file, a row or anything
else that the processes share, so state that has to be shared needs an
answer that works between processes, such as the database's own locks. An
application that has always run in one process may be relying on a lock
that stops protecting it when a second process is added.

### A framework's page

The Django page is a table of 100 orders, rendered from a template with
the filters that format a date, a number and a title. The site has
Django's admin installed and the usual middleware. No request used a
database.

```{image} ../images/performance/free-django.svg
:alt: Peak requests a second for a Django page, and the memory of the Python processes, for 16 threads split into 1, 2, 4 and 8 processes, with the GIL and free-threaded
:width: 100%
```

| The Django page, requests a second, peak (higher is better) | 1 process of 16 threads | 2 of 8 | 4 of 4 | 8 of 2 |
| --- | --- | --- | --- | --- |
| 3.15 | 74 | 193 | 386 | 564 |
| 3.15t | 227 | 297 | 378 | 439 |

- **One free-threaded process served three times what one process with the
  GIL did,** and two fifths of what 8 processes with the GIL did. For the
  plain loop, it served nearly as many as 8.

- **From 4 processes up, the build with the GIL served as many or more.**
  Each of its processes has few threads competing for the GIL, and its
  Python is a little faster.

- **On the free-threaded build, more processes still helped.** Eight
  processes of 2 threads served 1.9 times what one process of 16 did.

The threads were held up by what the framework shares between them. Two
things were found:

- **A lock that every thread takes.** Django keeps the current language
  in an object from the `asgiref` package, which takes a lock each time
  it is read, and the filters that format dates and numbers read it for
  each value. As a test, the same page was rendered outside a server
  with that lock taken out. Four threads then rendered 3.8 times what one
  did, where they had rendered 3.3 times with the lock.

- **The compiled template.** Every thread walks the same template
  objects, and the reference counts of those few objects are updated by
  every thread at once.

Those are not the whole of it. The test left out the site's middleware
and the server, and with them four threads served 2.6 times what one did.

Other frameworks and templates share different things, so this is a
reason to measure, and not a figure to expect. Later versions of the
packages may do better too: these were Django 6.1.4 and `asgiref`
3.14.0.

## Memory

This is the memory that the host and the workers held after 20 seconds
of requests for the Django page. Memory shared between processes is
counted once:

| Memory of the Python processes, MB (lower is better) | 1 process of 16 threads | 2 of 8 | 4 of 4 | 8 of 2 |
| --- | --- | --- | --- | --- |
| 3.15 | 99 | 111 | 134 | 181 |
| 3.15t | 157 | 197 | 275 | 428 |

- **The free-threaded build used more memory for the same processes.** It was
  over half as much again for one process, and more than twice as much for 8.

- **Each extra process cost more.** Going from 4 processes to 8 added about 12
  MB for each one with the GIL, and 38 MB without it. Muru forks its workers
  from a host that has imported the application, and what was imported stays
  shared until something writes to it. Less of it stayed shared on the
  free-threaded build.

- **One free-threaded process did not save memory here.** It held 157 MB and
  served 227 requests a second. Four processes with the GIL held 134 MB and
  served 386.

The sum comes out differently for an application where each process loads
a lot of data for itself. With 1 GB of data in each process, 4 processes
hold 4 GB of it and one process holds 1 GB, which is far more than the
build's own memory adds. If the data is loaded when the application is
imported, though, [preload](../how-it-works/preload.md) already shares much
of it between processes.

## Requests of uneven cost

Two requests in 100 that take far longer than the rest hold up the others.
[Workers and load balancing](load-balancing.md#requests-of-uneven-cost)
measures how servers differ in that. With the GIL, a fast request given to
a worker that is running a slow one takes turns with it. Without the GIL it
has a core of its own.

These are the requests of that page: each computes for 1 ms, and 2 in
100 compute for 50 ms more. They were sent at half, three quarters and
nine tenths of what 4 processes of 4 threads with the GIL could serve:

```{image} ../images/performance/free-uneven-p90.svg
:alt: p90 response time at 50, 75 and 90 percent load when 2 requests in 100 are slow, with the GIL and free-threaded
:width: 100%
```

| p90, ms (lower is better) | 50% load | 75% load | 90% load |
| --- | --- | --- | --- |
| 3.15, 4 processes of 4 threads | 1.4 | 6.2 | 27 |
| 3.15t, 4 processes of 4 threads | 1.5 | 1.5 | 3.4 |
| 3.15t, 1 process of 16 threads | 1.5 | 2.0 | 2.7 |
| 3.15, 1 process of 16 threads | refused 49% | refused 62% | refused 69% |

At half load the two builds were alike, since a fast request seldom met a slow
one. At nine tenths load, p90 was within 4 ms without the GIL, and 27 ms with
it. One free-threaded process did as well as four.

The [request phases](../howto/metrics.md#reading-the-phases) show where the
time went. With the GIL, a request waited on average 0.2 ms for it at half
load, 0.8 ms at three quarters and 2.3 ms at nine tenths, before its handler
was called. On the free-threaded build that wait is always 0.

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

| Requests a second, peak (higher is better) | 3.15 | 3.15t |
| --- | --- | --- |
| 1 worker, on the event loop | 485 | 444 |
| 1 worker, through `to_thread` | 469 | 2,165 |
| 4 workers, on the event loop | 1,913 | 1,721 |
| 4 workers, through `to_thread` | 1,833 | 2,248 |

The next table has the response times at three quarters of what the event
loops with the GIL could serve, which was 366 requests a second for 1 worker
and 1,437 for 4:

| p90 at 75% load, ms (lower is better) | 3.15 | 3.15t |
| --- | --- | --- |
| 1 worker, on the event loop | 62 | 83 |
| 1 worker, through `to_thread` | 58 | 1.7 |
| 4 workers, on the event loop | 7.4 | 26 |
| 4 workers, through `to_thread` | 17 | 3.2 |

- **On the event loop, the build with the GIL was a little better.** It
  served about a tenth more, as its Python is faster and the handlers take
  turns on either build. More cores take more `processes`.

- **On threads, one worker served 4.6 times as many requests.** With the GIL,
  moving the work to threads gained nothing, since the threads took turns with
  each other and with the loop.

### Streams beside views that compute

With the GIL, a thread that computes holds up the event loop of its worker,
so the events of open streams go out late. [WSGI and ASGI under
load](wsgi-and-asgi.md#cpu-views-beside-long-lived-streams-measured)
measures this, and finds that only a worker group for the streams keeps
them on time. The same measurement was made on each build: 2,000 open event
streams, each sent one event a second, beside the views of uneven cost.

The figure is p99, the 99th percentile, of how late an event reached the
client: 1 event in 100 was later than this:

```{image} ../images/performance/free-stream-lateness.svg
:alt: p99 of how late events reached 2,000 open streams, for four arrangements, with no load and at 50, 75 and 90 percent load, with the GIL and free-threaded
:width: 100%
```

With the GIL:

| How late events arrived on 3.15, p99, ms (lower is better) | No load | 50% load | 75% load | 90% load |
| --- | --- | --- | --- | --- |
| Muru WSGI, streams handed to ASGI | 1.4 | 19 | 92 | 110 |
| Muru ASGI, CPU through `to_thread` | 1.4 | 20 | 60 | 98 |
| Muru ASGI, CPU handed to WSGI | 1.4 | 41 | 50 | 100 |
| Muru WSGI, streams in a worker group | 1.8 | 1.4 | 1.4 | 1.7 |

Free-threaded:

| How late events arrived on 3.15t, p99, ms (lower is better) | No load | 50% load | 75% load | 90% load |
| --- | --- | --- | --- | --- |
| Muru WSGI, streams handed to ASGI | 1.4 | 1.3 | 2.2 | 3.4 |
| Muru ASGI, CPU through `to_thread` | 1.4 | 1.5 | 3.0 | 6.8 |
| Muru ASGI, CPU handed to WSGI | 1.4 | 1.5 | 2.7 | 5.4 |
| Muru WSGI, streams in a worker group | 1.9 | 1.4 | 2.5 | 3.2 |

- **Without the GIL, events were close to on time however they were served.**
  At three quarters load, p99 was 2 to 3 ms, where it had been 50 to 92 ms in
  the arrangements that share their workers with the views.

- **A worker group is no longer needed for that.** It kept events on time
  with the GIL, and on the free-threaded build it did no better than
  handing the streams to ASGI in the same workers. The lateness that is
  left is probably from the threads and the loops wanting the same
  cores.

The views beside the streams gained too. At three quarters load p90 of the
views was 12 ms with the GIL where WSGI workers also held the streams, and 2.0
ms without it.

## Granian on a free-threaded build

Granian also publishes builds for free-threaded Python. It called its
support for it beta in version 2.8.10, which was measured here, and calls it
stable from 3.0. It works differently there. With the GIL, Granian's
`--workers` are processes. On a free-threaded build they are threads of
one process, so an application always runs in a single process however
many workers are asked for. Muru's `processes` and `threads` mean the
same on both builds.

Each server had 4 workers here, and the WSGI servers had 4 threads in
each. Muru was also run as 1 process of 16 threads, which is the closer
match for Granian on the free-threaded build. The requests are those of
uneven cost, sent at half and three quarters of what Muru's WSGI workers
with the GIL could serve:

```{image} ../images/performance/free-servers-p90.svg
:alt: p90 response time at 50 and 75 percent load when 2 requests in 100 are slow, for Muru and Granian, with the GIL and free-threaded
:width: 100%
```

With the GIL:

| p90 on 3.15, ms (lower is better) | 50% load | 75% load |
| --- | --- | --- |
| Muru WSGI, 4 processes of 4 threads | 1.4 | 6.6 |
| Granian WSGI | 8.4 | 34 |
| Muru ASGI | 1.4 | 7.5 |
| Granian ASGI | 36 | 88 |

Free-threaded:

| p90 on 3.15t, ms (lower is better) | 50% load | 75% load |
| --- | --- | --- |
| Muru WSGI, 4 processes of 4 threads | 1.5 | 1.5 |
| Muru WSGI, 1 process of 16 threads | 1.5 | 2.1 |
| Granian WSGI | 1.4 | 1.4 |
| Muru ASGI | 1.5 | 16 |
| Granian ASGI | 53 | 125 |

- **For WSGI, the two servers were alike on the free-threaded build.**
  With the GIL, Granian's fast requests were held up more, because a
  connection stays with the process that accepted it, busy or not.
  Without the GIL its workers are threads of one process, and a fast
  request no longer takes turns with a slow one.

- **For ASGI, neither server gained.** Both compute on event loops here,
  and a loop runs one handler at a time on either build. A handler takes a
  little longer on the free-threaded one, so its loops were busier at the
  same rate, and requests waited longer.

The peak for a 14 byte response, over 64 connections kept open, measures
the servers and the machine, and not the application:

| Requests a second, peak, 14 byte response (higher is better) | 3.15 | 3.15t |
| --- | --- | --- |
| Muru WSGI, 4 processes of 4 threads | 51,000 | 53,300 |
| Muru WSGI, 1 process of 16 threads | 44,700 | 63,300 |
| Granian WSGI | 171,700* | 180,000* |
| Muru ASGI | 66,100 | 62,100 |
| Granian ASGI | 159,300* | 127,100 |

\* The load generator held this back, so the server could have answered
more. It had 2 cores, and used at least 95% of them.

- **Muru's figures here say how many cores there were.** It used 5 or more
  of the 6 in nearly every case. [Adding
  workers](throughput.md#adding-workers) explains that, and why Granian's
  peak is higher, and [When that cost
  matters](throughput.md#when-that-cost-matters) says when it does.

- **The ASGI peaks were lower on the free-threaded build,** Muru's by 6% and
  Granian's by at least a fifth. On Muru a request cost its worker 14% more
  CPU, most of it on the event loop, whose Python is a little slower without
  the GIL.

- **One Muru process of 16 threads answered 1.4 times as many without the
  GIL.** Its threads no longer took turns, so it used 5.2 cores where it had
  used 4.4.

This is what each held after those runs, for an application that holds
almost nothing itself. Muru's edge, a process of its own, is counted
apart. Granian has no such process:

| Memory, MB (lower is better) | Python processes, 3.15 | Edge, 3.15 | Python processes, 3.15t | Edge, 3.15t |
| --- | --- | --- | --- | --- |
| Muru WSGI, 4 processes of 4 threads | 79 | 24 | 118 | 24 |
| Muru WSGI, 1 process of 16 threads | 67 | not comparable | 83 | 23 |
| Granian WSGI | 104 | none | 71 | none |
| Muru ASGI | 88 | 28 | 124 | 30 |
| Granian ASGI | 103 | none | 60 | none |

One process with the GIL could not serve the load, so its edge held a
queue of waiting requests, and its memory says nothing about an ordinary
day.

## What to look for

| What you see | What can cause it | How to check |
| --- | --- | --- |
| More threads serve no more requests, and one core is in use | an extension module turned the GIL back on | [`muructl debug inspect`](#checking-that-the-gil-is-off), or `sys._is_gil_enabled()` in the application |
| More threads serve few more requests, and the cores are full | the threads update the same objects, and each request costs more | compare the CPU time of a request with 1, 2 and 4 threads: it rises |
| More threads serve no more requests, and the cores are idle | the threads wait for one lock | the CPU time of a request stays the same, and [the stacks](#checking-that-the-threads-run-side-by-side) show threads waiting in the same place |
| Every figure is a little worse than with the GIL | the build's own cost, with too little computing in parallel to pay for it | compare one process of one thread on each build |
| Memory went up after changing builds | the processes share less of what was imported | compare with the same number of processes, then with fewer |
| An ASGI application gained nothing | its handlers compute on the event loop, which is one thread | move the computing [to threads](#synchronous-code-on-threads) and measure again |
| Results are wrong now and then, and were not before | code that changes shared objects without a lock | send requests in parallel to one process of many threads, and check the answers |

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
| Packages with no free-threaded build, or that turn the GIL on | with the GIL | as [WSGI and ASGI under load](wsgi-and-asgi.md#choosing) says |

When in doubt, stay with the build that has the GIL. For the Django page
it served more requests in less memory, and packages need no special
build for it.

On a free-threaded build, start from the `processes` and `threads` that
the application has with the GIL, and then halve the processes and
double the threads for as long as it serves as much. The plain loop
could go down to one process that way. The Django page served less at
each step, and so does an application whose threads wait for [one
lock](#how-long-a-lock-is-held).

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
[Interpreters and environments](../howto/interpreters.md) says how the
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
page took 12 ms of CPU on one thread and 21 ms among 6.

A lock shows the other way round. A thread waiting for it uses no CPU, so
the CPU time of a request stays the same, the cores are not busy, and the
requests still take longer. `muructl debug stacks` shows what each thread
is waiting in.

To find how many threads are worth having, send the application the same
requests with `threads` at 1, 2, 4 and more, and stop where the requests
served stop rising.

### Comparing the two builds

Serve the same code on both, as two releases, and send part of the
traffic to each. [Rollouts](../howto/rollouts.md) describes how, and the
response times, errors and memory of each release can then be compared
on your own requests.

## Where the figures come from

The figures on this page are from the same machine as those of
[Benchmarking your own
application](benchmarking.md#where-the-figures-come-from): Linux on 8 cores
alike, with the servers on 6 of them and the load generators on the other
2. Muru was version 0.1.0a50 under the daemon, and Granian was 2.8.10. Both
builds of Python were 3.15.3, with the same versions of every package. The
ASGI servers ran on uvloop.

Every figure is the middle one of three. Each server was started three
times, and the starts went round the servers in turn, since one start of
the same server can now and then run Python much slower than the next.
Each measurement lasted 10 to 20 seconds.

The peaks were measured over connections kept open: 16 for one process
of one thread, 32 for ASGI, and 64 for the rest. The response times were
measured with visits that arrive at a steady rate, where each connection
carries two requests and is then closed. Memory is the proportional set
size that Linux reports, which divides each shared page among the
processes that share it.

Every request was answered 200, except where a table says that some were
refused. Those were answered 503, because Muru could tell that they would
not be reached in time, or because they had waited for as long as a request
may.

These are the limits of what was measured:

- The handlers that compute, apart from the Django page, are small loops
  written for the purpose. The Django page is one page of one framework,
  and uses no database.

- The processes were measured after seconds of work, and not days. Memory
  that grows with time does not show.

- The servers had 6 cores. A server with more may gain more from 6 threads
  and up than this one did, and an application whose threads hold each
  other up may gain less.

The applications, the script that ran the measurements and the script
that drew the charts are in the `bench/pages` directory of Muru's
source.
