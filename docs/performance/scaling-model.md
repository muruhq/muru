---
hide-toc: true
---

# Scaling model: an experimental calculator

Describe your application and your machine, and the calculator estimates how
many requests a second Muru could answer, what stops it going further, how
the cores divide between the edge and the workers, where a request's time
goes, and how much memory the edge needs.

:::{admonition} This is an experiment
:class: warning

The model was fitted to benchmarks of Muru on one machine, with up to 6 cores
and 8 workers, with nothing between Muru and the hardware. It describes that
machine well. For any other, or for more cores, its figures are estimates.

It does not allow for what a virtual machine costs. Muru usually answers
fewer requests in one than on the same hardware without it, so expect less
than the figures here, [most of all for very quick
handlers](#in-a-virtual-machine).

The model changes as Muru does, and as it is compared with benchmarks from
more machines.

Use it to see what limits what, and to choose what to try. Before you rely on
a figure, [measure your own application](benchmarking.md).
:::

```{raw} html
<iframe src="../_static/scaling-model/index.html" title="Calculator that estimates how Muru scales" style="width:100%;height:2200px;border:0"></iframe>
```

It starts with the first benchmark on the [Performance](../performance.md)
page: one WSGI worker and a handler that does nothing, with 5 cores to use, no
TLS, and connections kept open. Muru answered 32,200 requests a second there,
and the model was made to agree with that. Change the handler, the connections
and TLS to be like your own site's: "Database page" is closer to most
applications.

<a href="../_static/scaling-model/index.html">Open the calculator on its own</a>,
with more room. Its address there keeps the values you enter, so you can
bookmark or share them. It runs in your browser, and sends nothing anywhere.

## How it works

The peak is set by whichever of three limits is reached first:

- **Threads,** or concurrency under ASGI. A request holds one for its whole
  time, waits included.

- **The GIL,** or the event loop. In each worker one request at a time runs
  Python.

- **Cores.** The edge and the workers share them, so the edge's CPU time for
  a request counts as well as the handler's.

Muru's own work for a request is not a fixed cost. The busier Muru is, the
less each request costs, so the model reads the cost from measurements at
different rates: from about 0.2 ms in the edge at 100 requests a second to
0.05 ms at 30,000 and above. As the cores fill, each request also waits longer
for one, which the model allows for.

The edge's memory depends on how many connections are open and how many
requests it holds, running or waiting, and not on requests a second. Up to the
peak it holds only those that are running. Past the peak others wait in the
edge and add to its memory, up to [a limit on how many may
wait](../howto/timeouts.md#how-many-requests-may-wait). The calculator leaves
that out.

## Where a request's time goes

Two bars show what one request takes at your traffic, apart from your
handler: how long, and how much CPU. They are for a server with cores to
spare, so they leave out waiting for a thread or a core.

The time is in these parts:

- **Edge:** choosing the route and the worker, and passing the body of the
  response on.

- **Crossing to the worker and back:** from the edge writing the request to
  the worker having read it, and the same for the response. Most of it is
  waking the other process, so it takes longest at low rates, when both sleep
  between requests.

- **Worker:** a thread or the event loop starting the request, and getting it
  ready for the application.

- **Not timed by Muru:** the rest of what the client saw. That is the client
  itself, the network, and the edge reading the request and writing the
  response.

- **Opening the connection:** TCP, and TLS if the edge does it, divided among
  the requests on the connection. It is shown when connections are not kept
  open for long.

The edge's CPU time is much more than its part of the time. Most of its work
is reading and writing, which falls in the crossing and in the part that Muru
does not time. To see what the edge costs, look at the CPU.

The times are of a hello world at 300 to 10,000 requests a second, over 64
connections to a client on the same machine. Muru measures all but the last
two parts on every request, and reports them for your own application as
[`muru_request_phase_seconds`](../howto/metrics.md#where-a-requests-time-goes).
Opening a connection was timed by the client, 0.14 ms without TLS and 0.46 ms
with it, for clients that had been there before. A first visit takes longer
with TLS.

## What it was fitted to

The figures are of Muru 0.1.0a50 on CPython 3.15.3, with uvloop for ASGI, on
a Ryzen 7 5800H kept to 3.2 GHz. [Where the figures come
from](benchmarking.md#where-the-figures-come-from) describes the machine and
the method.

"How it compares with the benchmarks", at the end of the calculator, lists 88
measured peaks beside the model's estimate of each. 86 are within 10%, and the
typical difference is 3%. The model was fitted to many of the same results, so
this shows that it describes them, and not that it predicts others.

## On another machine

Two scores from Geekbench 6 stand for the speed of a machine. Those of
earlier versions are on another scale.

- **The single-core score** sets how fast a core is, for Muru's own work and
  for the part of your handler that uses the CPU. The time your handler
  spends waiting stays as it is. If you measured the handler on the machine
  you describe, tick the box that says so, and only Muru's work changes.

- **The multi-core score** shows how much each core slows down when all are
  busy, as with boost clocks, small efficiency cores, or virtual CPUs that
  share a core. It does not say how many cores there are, since in Geekbench
  6 it hardly grows past 32 of them. The calculator compares it with what is
  usual for the number of cores.

The scores it starts with are estimates for the benchmark machine. They are
the average of published results for its processor, lowered because it was
kept from its highest speed.

## In a virtual machine

The model knows how fast the cores are, but not that they belong to a virtual
machine. Two things there can lower the peak:

- **Waking a sleeping process or thread costs more.** Each request to Muru
  passes between the edge and a worker, so a quick handler, which leaves
  little else to do, is affected most.

- **The virtual machine may not get the cores you expect.** The host decides
  which real cores it runs on, and they can be slower ones or shared with
  something else.

As an example, 4 workers of 4 threads answered 59,300 hello world requests a
second in a virtual machine with 6 cores for the server, on a Mac mini M4. The
model says about 113,000 for cores of that speed. Part of the difference is
that this was Muru 0.1.0a47, which answered some 30% fewer hello world
requests than the version the model describes. But Muru also kept only about 4
of the 6 cores busy there, where the model expects nearly all of them. The
same computer was not measured without the virtual machine, so how much of
that is due to it is not known.

## What it leaves out

- **Requests that differ.** Every request here costs the same. Real traffic
  is mixed, and reaches less than these peaks.

- **Waiting under load.** Response times grow well before the peak, and the
  bars for a request's time do not show it. Plan to run at half to three
  quarters of the peak.

- **Large bodies, streams and WebSockets.** Every measurement was of small
  requests and responses.

- **Virtual machines,** as [described above](#in-a-virtual-machine).

- **More than 6 cores.** Nothing larger was measured. That the edge keeps
  scaling beyond them is an assumption.

- **Free-threaded Python,** where the threads of a worker can use more than
  one core. [Free threading](free-threading.md) has measurements of it.

- **Locks, databases and other services** that your requests may queue for.

- **The memory of threads.** More threads add a little to each worker.
