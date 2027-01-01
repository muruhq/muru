# Overload: when more requests arrive than can be served

Sooner or later more requests arrive than the workers can answer: a link is
shared widely, a crawler comes by, or a database slows down and each request
takes twice as long. No server can answer them all then. What differs is what
becomes of the rest, and of the ones it could have answered.

This page sends four servers half as many requests again as they can serve,
for 15 seconds, and follows what the clients got and how long the servers
took to recover. It then sends bursts, which look the same at first and are
not. It ends with what to set in Muru.

## What happens without a limit

A server that takes in every request puts those it cannot serve in a queue,
and serves the oldest first. The queue grows for as long as the overload
lasts, and the wait with it.

Clients do not wait forever. A proxy or a program has a timeout, and a person
closes the tab or reloads the page. A server that does not notice goes on to
run the request, and sends the answer to nobody. Once the queue is longer
than its clients wait, every request it runs is of that kind. It is as busy
as it can be, and nobody gets an answer.

It does not end with the overload. The queue that built up has to be worked
through first, and those who come in the meantime wait behind it.

There are two ways out, and Muru uses both:

- **Refuse what cannot be served in time,** at once, while the client is
  still there to be told.

- **Do not run a request whose client has left.**

## How each server queues

| Server | Where requests wait | What bounds the wait | When the client leaves first |
| --- | --- | --- | --- |
| Muru WSGI | in the edge, in one queue for the workers | the [queue timeout](../howto/timeouts.md#when-the-workers-are-behind), which is shorter while the workers are behind, and the [number that may wait](../howto/timeouts.md#how-many-requests-may-wait) | the request is dropped from the queue |
| Muru ASGI | on the workers' event loops, up to 1,000 for each worker, then in the edge | the same, for those that wait in the edge only | the request is not started, or is told with `http.disconnect` if it has been |
| gunicorn | in each worker process, and in the kernel's queue of new connections | nothing in the server | the request runs all the same |
| Granian, from version 3.0 | in each worker process | `--backpressure-timeout`, 1 second unless set, for a request that waits for one of the `--backpressure` places, and nothing once it has one | the request runs all the same |
| uvicorn | on the event loops, and in the kernel's queue of new connections | nothing, unless `--limit-concurrency` is set | the request runs all the same, and can ask whether the client has left |

## Clients that give up

Each request computes for 5 ms and waits for 15 ms, as a view that queries a
database does. Every server ran 4 workers, of 4 threads each for WSGI. They
were sent 70% of what they can serve for 10 seconds, then 150% for 15
seconds, then 70% again. Here a client closes its connection when it has had
no answer after 2 seconds:

```{image} ../images/performance/overload-answered.svg
:alt: Requests answered each second before, during and after 15 seconds of overload, for Muru, gunicorn, uvicorn and Granian, with clients that give up after 2 seconds
:width: 100%
```

The table is of the requests sent during the overload. Response times are
given as percentiles. p50, the median, is the time within which half of the
requests that were answered had their answer, and p95 and p99 the times within
which 95 and 99 in 100 had theirs. A server is taken to have recovered when
every request is answered again, with a p95 of no more than twice what it was
before.

| Clients that give up after 2 seconds | Answered (higher is better) | Refused with a 503 | Gave up (lower is better) | p50 | p99 | Recovered after (lower is better) |
| --- | --- | --- | --- | --- | --- | --- |
| Muru WSGI | 69% | 31% | none | 0.73 s | 0.74 s | 3 s |
| gunicorn | 26% | none | 74% | 1.0 s | 2.0 s | 27 s |
| Granian 3.0.0 WSGI | 66% | 22% | 12% | 1.4 s | 2.0 s | 6 s |
| Muru ASGI | 15% | 3% | 82% | 0.92 s | 2.0 s | 9 s |
| Muru ASGI, `concurrency` 8 | 70% | 30% | none | 0.68 s | 0.70 s | 3 s |
| uvicorn | 25% | none | 75% | 1.0 s | 2.0 s | 13 s |
| Granian 3.0.0 ASGI | 19% | 6% | 76% | 1.0 s | 2.0 s | 24 s |

- **Without a limit on the wait, the servers answered as usual for about 5
  seconds and then answered nobody.** That is when the queue became longer
  than 2 seconds. gunicorn answered no request at all for 29 seconds, and only
  8 of them were in the overload. Granian ASGI answered none for 24 seconds
  and uvicorn for 16.

- **They were busy the whole time.** About half of all the requests gunicorn
  and Granian ASGI ran in the test were for clients that had left, and 3 in 10
  of those uvicorn ran.

- **Muru WSGI went on answering as many as it can.** It answered 706 requests
  a second throughout, where 717 is the most it can do, and ran none for a
  client that had left. The other 3 in 10 were refused, half of them within a
  quarter of a millisecond.

- **Granian WSGI went on answering too, with a longer queue.** Each of its
  workers holds up to 256 requests for Python to run. A request waits up to a
  second to join them, and is then answered 503. One that joins last has over
  a second still to wait. So 12% of the clients left before their answer, and
  1 in 20 of the requests it ran was for one that had. Muru's queue is
  shorter, and it answered slightly more. Granian 2.8.10, which has no such
  limit, answered 35%, and for 18 seconds none.

- **The same limit did little for Granian ASGI.** It refused 6%. Most of the
  queue was probably on its event loops, where the limit does not reach. Muru
  ASGI has the same trouble.

- **Muru ASGI answered the fewest as it comes,** 15%, though it recovered
  sooner than the others. An event loop takes up to 1,000 requests, so the
  queue was in the workers, where Muru has no hold of it. With a `concurrency` of 8 the queue was in the edge, and it did
  as well as WSGI. [What to set in Muru](#what-to-set-in-muru) says when that
  is a good idea.

- **uvicorn's `--limit-concurrency` made no difference here.** Set to 100, it
  refused nothing, and the figures were the same. The connections past those
  uvicorn had accepted waited in the kernel's queue, where uvicorn does not
  count them.

## Clients that wait

The same load, from clients that wait for up to a minute:

| Clients that wait | Answered (higher is better) | Refused with a 503 | Connection reset | p50 | p95 | p99 | Recovered after (lower is better) |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Muru WSGI | 69% | 31% | none | 0.73 s | 0.74 s | 0.74 s | 3 s |
| gunicorn | all | none | none | 3.9 s | 7.3 s | 7.6 s | 26 s |
| Granian 3.0.0 WSGI | 79% | 21% | none | 1.4 s | 2.3 s | 2.4 s | 6 s |
| Muru ASGI | 85% | 15% | none | 4.8 s | 6.2 s | 6.6 s | 14 s |
| Muru ASGI, `concurrency` 8 | 69% | 31% | none | 0.69 s | 0.70 s | 0.70 s | 3 s |
| uvicorn | 97% | none | 3% | 2.7 s | 22 s | 30 s | 28 s |
| Granian 3.0.0 ASGI | 96% | 4% | none | 5.1 s | 8.5 s | 8.9 s | 24 s |

- **If every client waits, a server without a limit serves them all, late.**
  This is the case for having none. gunicorn answered every request, half of
  them after 4 seconds. An overload that lasts longer makes the wait longer.

- **Where clients wait, Granian WSGI answered more than Muru,** 79% of the
  requests to Muru's 69%. It served 756 a second to Muru's 708, and its longer
  queue held more that it could answer once the overload was over. The price
  is time: its answers took up to 2.4 seconds where Muru's took 0.74, its
  refusals took a second where Muru's took under a millisecond, and it
  recovered in 6 seconds where Muru took 3.

- **Muru answered as many as gunicorn in the same time, and told the rest at
  once.** During the overload each server answered about as many a second as it can: 708 on
  Muru WSGI, 709 on gunicorn. The difference is that gunicorn answered the
  others afterwards, while new requests waited behind them.

- **uvicorn's slowest answers took over 20 seconds.** When the kernel's queue
  of new connections is full, a client has to try again to connect, and waits
  longer each time.

A request answered 503 with `Retry-After: 1` can be sent again a second later,
which a program or a queue consumer can do by itself. A person sees an error
page, and may prefer it to a page that loads after 8 seconds, or may not. For
an application whose clients would rather wait, [raise
`queue_timeout`](#what-to-set-in-muru).

## Bursts

A burst is over before the queue is longer than anyone waits, so it is best
let in whole. That many requests were sent at the same moment to a server
with nothing else to do. The table gives how many were answered, and when the
last answer came:

| The same request as above, sent at once | 500 | 1,000 | 2,000 | 4,000 |
| --- | --- | --- | --- | --- |
| Muru WSGI, limit 2,500, as under the daemon | all, 0.7 s | all, 1.4 s | all, 2.9 s | 2,606, 3.7 s |
| Muru WSGI, limit 500, as under `muructl serve` | all, 0.7 s | 547, 0.8 s | 576, 0.9 s | 602, 0.9 s |
| gunicorn | all, 1.2 s | all, 1.8 s | all, 4.0 s | all, 6.8 s |
| Granian 3.0.0 WSGI | all, 0.7 s | all, 1.4 s | 1,839, 2.5 s | 1,885, 2.6 s |
| Muru ASGI | all, 0.7 s | all, 1.3 s | all, 2.6 s | all, 5.2 s |

| 1 ms of Python, sent at once | 500 | 1,000 | 2,000 | 4,000 |
| --- | --- | --- | --- | --- |
| Muru WSGI, limit 2,500, as under the daemon | all, 0.2 s | all, 0.3 s | all, 0.6 s | 2,888, 0.8 s |
| Muru WSGI, limit 500, as under `muructl serve` | all, 0.2 s | 608, 0.2 s | 750, 0.2 s | 909, 0.3 s |
| gunicorn | all, 0.2 s | all, 0.4 s | all, 0.8 s | all, 1.8 s |
| Granian 3.0.0 WSGI | all, 0.2 s | all, 0.3 s | all, 0.6 s | all, 1.1 s |
| Muru ASGI | all, 0.2 s | all, 0.3 s | all, 0.6 s | all, 1.1 s |

- **Up to its limit, Muru let a burst in whole.** The shorter wait does not
  begin until the workers have been behind for 2.5 seconds, which a burst of
  2,000 of these requests hardly reaches.

- **Past its limit, it refused some that it could have served.** The limit is
  there for the edge's memory, and not for the wait. It is low under
  `muructl serve` because a container has little memory to spare. A burst of
  2,000 quick requests would have been served in under a second.

- **gunicorn let every burst in,** as it lets in every overload, and so did
  Muru ASGI, whose event loops had room for 4,000.

- **Granian WSGI let in what it could start on within a second or so.** It
  refused none of the quick requests, where Muru's limit of 2,500 refused over
  1,000 of the 4,000. Of 4,000 slower ones it answered 1,885, and Muru with
  that limit 2,606.

## Memory

A request that waits takes memory where it waits. This is the most that each
server held during the overload, with clients that wait:

| Memory at the most, MB (lower is better) | Workers | Muru's other processes | Together |
| --- | --- | --- | --- |
| Muru WSGI, limit 500 | 116 | 148 | 263 |
| Muru WSGI, limit 2,500 | 116 | 181 | 297 |
| gunicorn | 133 | none | 133 |
| Granian 3.0.0 WSGI | 200 | none | 200 |
| Muru ASGI | 252 | 399 | 649 |
| Muru ASGI, `concurrency` 8 | 127 | 152 | 273 |
| uvicorn | 156 | none | 156 |
| Granian 3.0.0 ASGI | 291 | none | 291 |

Muru's other processes, the edge among them, held about 87 MB before the
overload. A waiting request costs Muru more than it costs the others, which
leave part of their queue to the kernel. That is why Muru limits how many may
wait. The figure to note is Muru ASGI's: requests that wait in the workers
take memory in the edge as well and are not under that limit. [Where the
memory goes](../howto/containers.md#where-the-memory-goes) has figures for a
small container.

## What to set in Muru

Most applications need to set nothing. The wait and the limit adapt to an
overload by themselves for a WSGI application.

- **An ASGI application whose requests compute:** set `concurrency` so that
  its requests wait in the edge. Take the places that its [requests in
  flight](wsgi-and-asgi.md#enough-places-for-the-requests-in-flight) need when
  it is busy, and a few more. Set too low, it holds back an application whose
  requests mostly wait for something else. An application with event streams or
  WebSockets needs places for those too, or a [worker
  group](../howto/worker-groups.md) of their own for them.

- **Clients that would rather wait than be refused:** raise `queue_timeout`.
  The shorter wait is a fifth of it, so 30 seconds gives 6 in an overload.

- **Bursts larger than the limit, of requests that are answered quickly:**
  raise [`max_queued_requests`](../howto/timeouts.md#how-many-requests-may-wait),
  and give the container the memory for it.

- **A slow part of the site that takes the workers from the rest:** give it a
  [worker group](../howto/worker-groups.md). Each group has a queue of its
  own, and only the one that is behind refuses requests.

- **More workers, if there are cores for them.** Refusing requests keeps a
  site answering through an overload. It does not make the site larger. A group
  that [scales](../howto/scaling.md) counts refused requests as a reason to
  grow.

[When the workers are behind](../howto/timeouts.md#when-the-workers-are-behind)
says where the log, the metrics and `muructl requests` show that it is
happening.

With gunicorn or uvicorn the limit has to come from what is in front of them.
A proxy that limits the connections to each server, and gives up on a request
after a few seconds, does part of the same work. That was not measured here.
Granian has a limit of its own from version 3.0, which `--backpressure` and
`--backpressure-timeout` set. Only the defaults were measured here.

## What to look for

| What you see | What can cause it | How to check |
| --- | --- | --- |
| The workers are busy and clients report timeouts | the server runs requests whose clients have left | compare how long the requests waited with how long your clients wait |
| The site stays slow for a while after the traffic has gone | a queue is being worked through | in Muru, `queue` in the [request phases](../howto/metrics.md#reading-the-phases) and the requests `muructl requests` shows as queued |
| Answers 503 `queue_too_slow` in ordinary traffic | too few workers, or one slow path that takes them all | the CPU in use, and the slowest routes |
| Answers 503 `queue_full`, and no warning that the workers are behind | bursts larger than the limit | raise the limit, if the edge has the memory |
| Connecting takes seconds | the kernel's queue of new connections is full | `ss -ltn` shows it as `Recv-Q` |

## Where the figures come from

The figures on this page are from the same machine and the same versions as
those of [Benchmarking your own
application](benchmarking.md#where-the-figures-come-from), but for Granian,
which was version 3.0.0. The servers had 6 cores and the client 2. Muru ran under `muructl serve` with its
defaults, where the table does not say otherwise, and without a limit on the
connections from one address, since all came from one. The ASGI servers ran on
uvloop. No proxy was in front of any server.

What a server can serve was measured first, with 32 connections: 717 requests
a second on Muru WSGI and 777 on Muru ASGI. Every server of an interface was
sent 150% of that figure. For Granian WSGI, which can serve 745, that is 144%.

Every request came on a connection of its own, evenly spaced, and was not
sent again when it was refused. Real clients do send theirs again, which
makes an overload last longer. Each figure is the median of three runs, each
on a server started afresh.
