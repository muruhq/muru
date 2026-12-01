# 20. Future ideas

```{admonition} Design specification
:class: note

This page is part of the Muru design specification and describes intended
design, for contributors. The user documentation is authoritative for released
behaviour. See the [specification index](index.md) for status and how the
specification is maintained.
```

Recorded for later evaluation and not committed scope. Implementations must not foreclose them.

## 20.1 Managed HTTP server releases

Beyond the limited form in section 9.9: autoscaling by instances using the edge's request signals, socket activation (LISTEN_FDS) so instances restart without refusing connections, and more server profiles. Issues to weigh then: two process managers competing (the server's own master against Muru's scaling), weaker readiness than warm-up gating, and per-instance memory without shared preload.

## 20.2 gRPC service mounts

Beyond the gRPC mounts of section 6.13: servicers written for grpclib or betterproto, and broader coverage of grpc.ServicerContext.

## 20.3 Sub-interpreters

Sub-interpreters run inside a worker process and use that process's interpreter build, the release's, so they never stand in for another build or Python version. Two uses are possible:

- **Isolation**, like mod_wsgi's application groups: interpreter = 'isolated' on a mount gives it its own sub-interpreter in each worker, with its own sys.modules and globals, so independent applications or settings modules can share processes.
- **Parallelism:** a group could run several sub-interpreters per worker, each with its own GIL (Python 3.12 and later), for example processes = 2, interpreters = 4, threads = 4, with the edge counting slots as interpreters times threads.

Caveats to weigh: with preload and fork, workers share the application's memory copy-on-write, whereas each sub-interpreter imports the application separately and shares no Python objects except immortal core objects, so per unit of parallelism they are likely to use more memory than forked workers. Their advantages are fewer processes and descriptors, faster communication between interpreters, and isolation. Every compiled extension an application imports must support per-interpreter isolation, and many do not yet. Muru's own runtime library would need sub-interpreter support too, which PyO3 does not yet provide as far as is known, so the bridge might drive sub-interpreters through the C API from Rust with a minimal per-interpreter module. Section 6.12 keeps the worker internals ready for this.

## 20.4 Uploads

Upload progress reporting by upload id, and resumable uploads using the tus protocol on the same spool.

## 20.5 Shadow traffic

Mirroring safe requests to a candidate release and discarding its responses, with comparison metrics.

## 20.6 Predictive scaling

Learning daily and weekly patterns from history and proposing or applying schedules.

## 20.7 Shared memory on the worker link

The link's frames are plain bytes, so a transport other than a Unix socket could carry them. Two forms have been considered and deferred: a memfd for individual large in-memory response bodies, passed like a FILE frame and sent by the edge from the shared pages, which saves one copy per byte and pays off only above a few hundred kilobytes; and a shared-memory ring per connection with futex or eventfd signalling in place of the socket altogether, which saves the kernel copies and syscalls per frame but needs its own flow control, dead-peer detection and a second signalling design on macOS. Neither is justified by the phase 0 numbers, where the link's cost per byte sits below any realistic network link. The frame format must stay transport-neutral so either can be tried later.

## 20.8 Raw streams after Upgrade or CONNECT

An ASGI extension carrying an unframed bidirectional byte stream over the existing worker stream, for custom protocols, keeping the edge in the path. Handing raw client sockets to workers was considered and rejected (TLS, HTTP/2 and HTTP/3 multiplexing, buffered bytes, loss of limits and drains).

## 20.9 Sync and async helpers

Muru-bound versions of sync_to_async and async_to_sync, running on the worker's thread pool and loop with the caller's context, could be added under muru.asgi if applications want them. They are not in scope: asgiref's work unchanged under Muru and are what Django uses, muru.loop() covers the raw need, and generic versions bring the calling-convention introspection problems that wrapt's markers exist to solve. Any version added would be a plain closure so that inspect.iscoroutinefunction is right by construction.

## 20.10 Sanitizer builds of the extension

ThreadSanitizer finds data races in native code, which on the free-threaded build are the bugs a stress test only sometimes provokes, and a debug CPython (--with-pydebug) asserts on thread state and reference counting mistakes in C API use. Neither interpreter is provided by uv, so a nightly job would build CPython from source with the sanitizer or in debug mode, build the extension against it with the matching Rust sanitizer flags, and run the integration suite. Deferred because PyO3's types already enforce GIL and thread-state discipline in the bridge, and the many-threads stress test of section 6.11 runs on every free-threaded test run; the job would be worth adding once the extension carries more native code of its own, or if a race is ever suspected.

## 20.11 Admin API client for applications

An application hosted by Muru could manage the instance it runs in: deploy and drain releases of other applications, apply routes, watch events and wait for releases. The motivating case is a front end that provisions a per-user instance of some other application on demand, for example a workshop site that deploys a containerised application per logged-in user with a memory limit and shutdown on idle, and tears it down afterwards. The operations already exist on the muru.admin.v1 service (section 10), so the work is a client and an access model, not new daemon operations.

**Client.** A typed facade over stubs generated from proto/muru/admin/v1/admin.proto (which `muructl proto export` writes out for any client, section 10.6), published as a separate distribution (for example muru-admin, importable as muru.admin) rather than inside the runtime library, because grpcio is a large compiled dependency and every host and worker imports muru. Both a sync and an asyncio client from the same stubs, since a WSGI front end wants blocking calls and an ASGI one wants awaitables, and the streaming operations (WaitRelease, WatchEvents, TailLogs) read best as async iterators. The client connects to the admin socket or, later, to the TCP listener with mTLS (phase 5); it never travels over the worker link, which remains the data plane. A client over the JSON gateway with no gRPC dependency is a possible lighter alternative and would share the facade.

**Access.** Section 12 and ADR 0026 make access off by default: the socket belongs to the daemon and applications run as the service user or their own account, so a worker cannot connect unless the operator grants it. The grant must be narrower than membership of the socket's group, because the full API includes deploying a release that runs as root and daemon-level operations such as Shutdown, UpgradeDaemon and ApplyConfig over every application. Before any application is given access the API needs principals and scopes, listed under roles in section 12 and not yet designed:

- A per-application grant in configuration naming the permitted operations and the applications they may act on, for example deploy, drain and watch over applications whose names match a prefix, and never the daemon-level operations.
- A credential identifying the release as the principal, minted by the daemon when the release starts and passed in the environment, or a per-application admin socket, rather than a Unix group shared by every grantee.
- The principal recorded in every event and audit entry, so the dashboard shows which application made each change.

The same mechanism would serve a separate admin UI with control (issue 549) and TCP access in phase 5, so it should be designed once, in an ADR, before either is built.

**Dependencies and timing.** The workshop case also needs container releases (section 8), memory limits through cgroups, and scale to zero or shutdown on idle, all phase 4 items; a front end that itself runs in a container reaches the admin socket only through a bind mount or the phase 5 TCP listener. The client and access model fit at the end of phase 3 or the start of phase 4 so they are ready when those arrive. Until then a separate process with permission on the admin socket can drive an instance with generated stubs or the JSON gateway, which needs no change.

## 20.12 PROXY protocol

Accepting the PROXY protocol on a listener, for a load balancer that passes TCP through without terminating HTTP and cannot preserve the client's source address (ADR 0029). The header is not authenticated, so the design would be strict: off by default and per listener, required from the listed sources and never parsed from any other, a connection from a listed source closed without a valid header, no optional mode, v2 parsed to a size cap within the header read timeout with its extensions ignored, and the address it gives standing for the client without making that client trusted for forwarded headers.

## 20.13 HTTP response trailers for ASGI

Serving the ASGI HTTP trailers extension on ordinary responses: `http.response.start` with `trailers` set, then `http.response.trailers` messages after the body, sent by the worker on the END frame as a gRPC call's are, and by the edge as HTTP/2 trailers or on a chunked HTTP/1.1 response to a client that accepts them. Until then the extension is not advertised in the scope, and a trailers message is refused.

## 20.14 Access log format templates

A format for the access log written as a template of named fields, for an analyser or a pipeline that reads neither JSON nor the combined format (section 11.2). It needs a syntax for the fields, escaping rules for each value, and a decision on whether `muructl logs --access` can still read what it writes; the two named formats cover Muru's own tools and the common analysers meanwhile.

## 20.15 Values from outside in applied files

Applied files are applied as written (section 10.3, ADR 0079). Ideas for a value that comes from outside them, kept in issue 939: a `dotenv` secret store or an `--env-file` on muructl app set and muructl deploy, `pass_env` for one application where it is node-wide, and `${VAR}` interpolation with an export `--param`, which the specification once named and which was never built. A value a platform injects is reached today through an `env` secret store (section 10.8).

## 20.16 Release variants

Some differences cannot be applied after the fork, because they need a differently initialised interpreter: a free-threaded build, another Python version or another environment. A release has one interpreter and one environment (section 7.1), so today such a difference is another release or another application (section 6.11). Release variants would put several in one release: each variant its own host, with its own interpreter, environment build, environment variables and preload, and its own worker groups, with the release's top-level settings describing an implicit default variant so that a release without variants is unchanged. Their purpose is to serve a release's CPU-heavy paths on a free-threaded build and the rest on a regular one while traffic, readiness, canaries and rollback still treat the release as one unit, so a page and the API calls it makes always come from the same code version. Issue 1071 keeps the idea.

```
release shop@r42
  variant default   Python 3.14, one host, one preload
    group default   paths not claimed elsewhere
    group hot       /api/status
  variant ft        Python 3.14t, its own host and preload
    group heavy     /api/heavy/
    group batch     /api/batch/
```

```toml
[app.shop.release.r42]
python = '3.14'                      # default variant
processes = 2
threads = 8

[app.shop.release.r42.groups.hot]
paths = ['/api/status']
threads = 50

[app.shop.release.r42.variants.ft]
python = '3.14t'
require_free_threading = true

[app.shop.release.r42.variants.ft.groups.heavy]
paths = ['/api/heavy/']
processes = 1
threads = 32
```

- **What a variant may change:** interpreter, environment build and environment variables, plus everything a group can set. The source is always the same; a different source is a different release.

- **Path selection:** paths are matched across all groups of all variants in the release, with the most specific match winning. Each path belongs to exactly one group, so the path selects both the variant and the group. Variants need no route entries of their own.

- **Mounts** are defined once at release level and can be loaded by groups in any variant.

- **Traffic, readiness and rollback** apply to the release as a whole. Bucketing picks the release, then the path picks variant and group. A release is ready only when the required groups of every variant are ready and its release checks, sent through the edge's routing, exercise variant selection as a client would; canaries move all variants together, and rollback reverts them together.

- **Builds and bytecode:** each variant builds its own environment from the release's lock, under STATE/envs/APP/RELEASE/VARIANT, since 3.14 and 3.14t cannot share one. The release's redirected bytecode directory serves every variant, since bytecode files are named by cache tag and a regular and a free-threaded build of the same version can share them (section 8.2); precompilation runs with each variant's interpreter, and `python`, `build` and `bytecode` may be set per variant.

- **Cost:** each variant has its own preload and environment, so memory grows by roughly one preloaded application per variant, and a plan's memory fit (section 10.4) must count them. The daemon needs a host per variant, path matching across variants and readiness across them.

Nothing builds variants and nobody has asked for them. Two applications from the same source with a route give mixed interpreters by path without them; what they lose is atomic deploys, canaries and rollbacks across the two. Adding variants later changes nothing for a release without them (ADR 0102).
