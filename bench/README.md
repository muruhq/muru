# Benchmarks

Scenarios and scripts for the performance comparisons in section 15.4 of the
design specification. There are three scenarios, each a WSGI application
under `apps/`:

| Scenario | Application | Measures |
| --- | --- | --- |
| hello | `hello.py`, a 14 byte response | per-request overhead |
| large | `large.py`, one 1 MiB response | bulk transfer and copies |
| chunks | `chunks.py`, 1000 yields of 16 bytes | per-chunk cost and coalescing |

`run.py` starts each server in turn, warms it up, measures it with
[oha](https://github.com/hatoo/oha) and stops it. The comparison set is
gunicorn (sync and gthread), uvicorn (WSGI interface), Granian and
mod_wsgi-express in three configurations: embedded mode, daemon mode with
defaults, and daemon mode with reloading disabled and the queue timeout set
to 0. Servers that are not installed are skipped.

Muru is run three ways:

| Server | What it is |
| --- | --- |
| `muru` | `muructl run` with `--access-log none`, as the other servers log nothing per request |
| `muru-logged` | `muructl run` with its default access log to the terminal |
| `muru-baseline` | an earlier build, given with `--baseline-muructl` and `--baseline-python` |

```
just bench --list                                   # what is installed
just bench                                          # everything, 10 s each
just bench --servers muru,gunicorn-gthread --scenarios hello --duration 20s
just vm-bench --baseline a1e7a67 --connections 32 --repeat 3
```

Muru is run from `target/release/muructl` (`cargo build --release -p muructl`,
or set `MURUCTL`), with the runtime library built optimized into the
interpreter running the harness (`cd packages/muru && uv run --project ../..
maturin develop --release`; `just dev` builds it unoptimized, which is not
what a wheel ships). `just vm-bench --baseline REV` builds REV the same way
beside the working tree, in the VM, and runs it as `muru-baseline`, so that
the cost added to a request since then is measured on the same machine in
the same run. Neither has the profile-guided optimization of a release's
`muructl`, which is only in the measurements for the documentation, below.
a1e7a67 is the phase 0 merge, whose numbers are in ADR 0021. The Python servers come from the `bench`
dependency group (`uv sync --group bench`). mod_wsgi-express needs Apache
httpd with its development files (`brew install httpd` on macOS, `apt install
apache2-dev` on Debian or Ubuntu) and then `uv pip install mod_wsgi`, which
builds against them; it is not in the dependency group for that reason.

Results are stored as JSON under `results/` (ignored by git); `just
vm-bench` leaves them in the VM, under `~/muru/bench/results/`. Run on Linux
for representative numbers; macOS numbers are useful only relative to each
other on the same machine.

Servers without keep-alive (gunicorn sync, and uvicorn's WSGI interface)
open a new connection per request, which exhausts the ephemeral port range
within seconds on macOS and corrupts the run that follows with connection
errors. On macOS keep `--connections` at 32 or below and pass `--pause 15`
so the TIME_WAIT sockets drain between servers; a run reports its success
rate and error counts, and anything below 1.0 is not a valid measurement.

## The documentation's figures

Muru is measured for the documentation as a release has it, with `muructl`
built with profile-guided optimization:

    just pgo

That builds `muructl` twice, with the training load of `packaging/pgo/`
between, and leaves it as `target/pgo/muructl`, which the scripts in `pages/`
run unless `MURUCTL` names another. Do not name a plain release build: it
answers about 15% fewer requests a second of a hello world than what users
install. Build it again after any change to the code. The runtime library has
no such step and is built optimized, as above. The VM recipes below do both.

`pages/` holds the measurements behind the Performance page of the
documentation and the pages under it, in `docs/performance/`. For all of
them but the Free threading page it has the application (`pages_app.py`), the script that runs Muru,
gunicorn, uvicorn and Granian through each scenario (`run.py`), and the
script that draws the pages' charts and prints their tables from the
results (`charts.py`). `records.py` works out from the visits' records how
a server shared its requests out.

`run.py`'s docstring describes each scenario. Between them they measure
a hello world and Muru's share of a longer response, requests of uneven
cost, how evenly each server shares requests among its workers, the peak
with 1 to 4 workers and on 3 to 6 cores, what a request costs as the load
grows, a blocking handler on a pool of threads, gunicorn and uvicorn with
their connections spread among their processes, every server behind nginx
in four arrangements, TLS, each server as it would be deployed for HTTPS,
the key of its certificate, idle connections, quick requests beside slow ones
on the event loop, on threads and in a worker group, and CPU views beside
long-lived event streams (`mixed_app.py`). Muru runs under the daemon,
and under `muructl run` and `muructl serve` as well where the pages
compare the three.

Most scenarios send their requests as visits: new connections at a steady
rate, each sending two requests and closing. `oha` keeps its connections
for a whole run, which no visitor does and which favors Muru over servers
whose processes accept connections themselves, so it is used only where
the cost of a request or a server's peak is what is measured. Two clients
written in Rust are in `held/`: `visits` sends the visits, and `held`
holds the event streams open.

Every response but the hello world's says in a header which process
answered it, when, and with how much CPU, and the visits client keeps a
line for each request. From those a run of visits reports, under `served`:

- how many requests each worker took;

- how many were given to a worker when another had more room, against how
  many chance would have, as `sharing`: 1 is every request given to the
  worker with the most room, 0 is chance, and below 0 is worse than it;

- how long requests waited while another worker was free;

- the CPU each worker used for the same work. About one process in a
  hundred runs the same Python much slower than the rest for as long as it
  lives, and a cell with such a worker is printed as `SLOW WORKER` and
  should be measured again. Requests that take under 0.2 ms of CPU are too
  short to tell.

`--records DIR` keeps the line of every request, compressed, for other
uses. `python bench/pages/records.py FILE` summarizes one. Each cell also
has the CPU a request takes in the edge, the workers and nginx, by thread,
and how late the client was in sending (`late`), which is no fault of the
server's.

Every ASGI server runs on uvloop, and is told to rather than left to find
it, so that they are compared alike. Muru's default is asyncio, and the
`loops` scenario measures it on both.

What a millisecond of Python is, in loop iterations, is measured once at
the start of a run and shared by every server, so that each does the same
work for a request. A cell printed as `DISTURBED` had another process in
the machine take a tenth of a CPU or more while it was measured, and
should be measured again.

The measurements run on Linux only, with nginx installed for the
scenarios that use it, and take several hours in all; name scenarios to run
only those:

    just vm-bench-pages --server-cpus 0-5 --load-cpus 6-7
    uv run python bench/pages/charts.py bench/results/pages-<time>

A load generator on two CPUs holds back the fastest servers at the peak of
a hello world, which then measures the client. `--peak-server-cpus` and
`--peak-load-cpus` divide the CPUs another way for those peaks alone, such
as 0-4 and 5-7.

`just vm-bench-pages` leaves its results in the VM, under
`~/muru/bench/results/`; copy the directory to the host before drawing the
charts.

A virtual machine is enough to try the scenarios. The figures in the
documentation come from a Linux machine of 8 cores alike, with no virtual
machine, its clock held at one speed and nothing else running. There
`run.py` and `free.py` are run by themselves, with the servers on 6 cores,
one hardware thread of each, and the clients on the other 2:

    python bench/pages/run.py --server-cpus 0,2,4,6,8,10 --load-cpus 12-15 \
        --peak-server-cpus 0,2,4,6,8 --peak-load-cpus 10-15

Some of a run can be measured again by itself. A scenario that takes its
rates from another's finds them in the run that `--earlier` names,
`--servers` measures some of the servers only where a scenario allows it, and
`--tls-parts` and `--mixed-parts` name parts of two long ones. Each cell says
which version of its server it measured. For Granian alone, with the version
installed in the interpreter that runs the script:

    python bench/pages/run.py idle mixed --mixed-parts limit --servers granian \
        --earlier bench/pages/results --server-cpus 0,2,4,6,8,10 --load-cpus 12-15

The results the pages were written from are kept in `pages/results/`, with
the versions and the machine in `manifest.json`, so the charts and tables
can be redrawn without a run. `keep.py` copies a run there, and leaves out
each run's requests by second and its histograms of response times to keep
the files small. A run of some of the scenarios or servers replaces only what
it measured again, and `manifest.json` lists it under `later`:

    uv run python bench/pages/keep.py bench/results/pages-<time>
    uv run python bench/pages/charts.py bench/pages/results

`scripts/check-performance-charts.py`, which `just lint` and CI run, draws the
charts from `pages/results/` and fails when one differs from the
documentation's, or when the calculator below has other figures. It does not
read the tables of the pages: compare those with what the scripts print.

The calculator on the Scaling model page, which is
`docs/_static/scaling-model/index.html`, lists Muru's measured peaks beside
its own estimates of them, and shows the parts of a request's time that the
`rates` scenario measured. After a new run, put the new figures into it, then
open it and see how far off the estimates are:

    uv run python bench/pages/scaling_model.py

The Free threading page has scripts of its own, which use the others'.
`free.py` runs each scenario on a Python with the GIL and on a
free-threaded one, with three starts of each server, and its docstring
describes them. The handlers are in `free_app.py` and a Django page in
`django_app.py`, and `free_charts.py` draws the charts and prints the
tables. The VM recipe installs the free-threaded Python, and builds Muru
for it. The whole run takes four to five hours:

    just vm-bench-free-threading --server-cpus 0-5 --load-cpus 6-7
    uv run python bench/pages/free_charts.py bench/pages/results

Its results are the `free-*.json` files in `pages/results/`, with
`free-manifest.json` beside them. Seven of their cells are of rates that one or
two processes with the GIL cannot serve. Those are from a later run than the
rest, of the same loads, since the edge had begun to refuse what it cannot
serve in time.
