---
hide-toc: true
---

# Scaling model: an experimental calculator

Describe your application and your machine, and the calculator estimates how
many requests a second Muru could answer, what stops it going further, how
the cores divide between the edge and the workers, and how much memory the
edge needs.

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
TLS, and connections kept open. Muru answered 26,100 requests a second there,
and the model was made to agree with that. Change the handler, the
connections and TLS to be like your own site's: "Database page" is closer to
most applications.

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
different rates: from about 0.21 ms in the edge at 100 requests a second to
0.08 ms at 35,000. As the cores fill, each request also waits longer for one,
which the model allows for.

The edge's memory depends on how many connections are open and how many
requests wait, and not on requests a second. Past the peak, requests wait up
to their queue timeout, 5 seconds unless set, so many pile up. In the one
benchmark that ran that way the edge reached 384 MB, where the model says
about 320.

## What it was fitted to

The figures are of Muru 0.1.0a50 on CPython 3.15.3, with uvloop for ASGI, on
a Ryzen 7 5800H kept to 3.2 GHz. [Where the figures come
from](benchmarking.md#where-the-figures-come-from) describes the machine and
the method.

"How it compares with the benchmarks", at the end of the calculator, lists 88
measured peaks beside the model's estimate of each. 86 are within 10%, and
the typical difference is 3%. The model was fitted to many of the same
results, so this shows that it describes them, and not that it predicts
others.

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
second in a virtual machine with 6 cores for the server, on a Mac mini M4.
The model says about 90,000 for cores of that speed. Its estimate of the CPU
time for a request was close, but Muru kept only about 4 of the 6 cores busy
there, where the model expects nearly all of them. Part of the difference is
also that this was Muru 0.1.0a47, and hello world requests have become about
13% quicker since. The same computer was not measured without the virtual
machine, so how much of the rest is due to it is not known.

## What it leaves out

- **Requests that differ.** Every request here costs the same. Real traffic
  is mixed, and reaches less than these peaks.

- **Response times.** They grow well before the peak. Plan to run at half to
  three quarters of it.

- **Large bodies, streams and WebSockets.** Every measurement was of small
  requests and responses.

- **Virtual machines,** as [described above](#in-a-virtual-machine).

- **More than 6 cores.** Nothing larger was measured. That the edge keeps
  scaling beyond them is an assumption.

- **Free-threaded Python,** where the threads of a worker can use more than
  one core. [Free threading](free-threading.md) has measurements of it.

- **Locks, databases and other services** that your requests may queue for.

- **The memory of threads.** More threads add a little to each worker.
