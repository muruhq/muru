# 5. Worker protocol

```{admonition} Design specification
:class: note

This page is part of the Muru design specification and describes intended
design, for contributors. The user documentation is authoritative for released
behavior. See the [specification index](index.md) for status and how the
specification is maintained.
```

The edge talks to each worker over a private link: a Unix socket the worker listens on and the edge connects to, carrying a small framed protocol whose structured payloads are protobuf messages. The edge parses HTTP once and sends typed frames, so no HTTP is re-serialized between edge and application, which removes request smuggling and desync risks on this hop. The protocol is internal (package muru.worker.v1) and versioned so that the daemon and runtime library can be upgraded independently within a compatibility window. The control plane between daemon and worker is separate and uses gRPC (section 5.9).

[ADR 0021](../adr/0021-framed-worker-link.md) records the choice of this link over gRPC, with the phase 0 measurements.

## 5.1 Transport and connection model

- **One request per connection.** A connection carries one request at a time, from its REQUEST frame to the end of its response, and is then idle and ready for the next. There is no multiplexing, so there is no head-of-line blocking between requests and no flow control to build: a slow consumer in one direction stalls only that connection, and the socket's own buffering is the credit.

- **Persistent, pooled.** The edge keeps a pool of connections per worker. A connection is opened when a request needs one and none is idle, kept open afterwards, and closed when it has been idle for a minute (below). The two directions are independent tasks on both sides, so a response can start before the request body has been sent, and the request body keeps flowing while the response streams back. Each connection opened is counted by how it went and timed, and the time is the `connect` phase of the request that opened it (section 11.1, issue 1294).

- **Bounded by what the worker declares.** The worker's HELLO states how many requests it runs at once on threads (its slots) and how many it holds on its event loop (its async slots). The edge keeps a count for each side and never has more requests in flight at a worker than those bounds, and queues beyond them per worker group with queue_timeout (section 4.5), which is shorter while the workers are behind, and max_queued_requests (section 4.18). The worker enforces the same bounds by refusing extra connections. The slots are the threads of its shared pool, declared when anything the worker serves runs on them, and the async slots its event loop's concurrency, declared when it has a loop. The side that runs a request counts it ([ADR 0048](../adr/0048-a-request-counts-against-the-side-that-runs-it.md)): a request counts against its mount's own slots when the mount has them, else against the side its mount runs on, the threads for a WSGI application and the event loop for an ASGI or gRPC one, whichever the default mount is. worker_type names the default mount's side and HELLO names each named mount's. The edge chooses a worker with a place free on the count the request will take, and among those by section 4.5: the most places free for a request that runs on threads, and the fewest ordinary requests on the loop for one that runs there. A DETACH frame moves a request between the two counts when it is handed from one side to the other, taking its place on the other side even when that count is full, after which that side's next free place goes to it; the side's busy count includes the requests over its bound, which handoffs to the loop are not held to (section 6.14).

- **Capabilities, not kinds.** The edge acts only on what HELLO declares: slots, async_slots, the side each mount runs on, websockets, files, max_message_size. It does not treat WSGI and ASGI workers differently. A mount that does not accept websocket scopes receives upgrade requests as ordinary http scopes.

- **Unix sockets only** in production, one listener per worker in the release's run directory. A loopback TCP form exists for experiments. Descriptors pass over the same socket with SCM_RIGHTS (section 5.7).

- **Both ends in Rust.** The worker side is in the Rust extension, started after fork. Nothing on the link involves Python until a request is handed to an application thread or the event loop.

- **What a connection holds (issue 1359).** Each end reads a link connection through a buffer of 8 KB (`muru_proto::frame::READ_BUFFER`), which a connection has only while there is something in it still to be used (`muru_proto::reader`, issue 1561). A thread keeps up to four such buffers to hand, takes one as it reads, and has it back when all of it has been used or there was nothing to read, so a connection that waits, for its next request, for an application or for the next message of a stream, has none. 8 KB takes a frame header and nearly every request and response head in one read; a payload longer than the buffer is read straight into the memory it is kept in and does not pass through it. It was 32 KB. With a worker's buffer at 32 KB and at 8 KB, requests a second and the worker's CPU for each request were the same within the variation between runs, for request heads with 6 KB and 12 KB of cookies and request bodies of 16 KB and 1 MiB. In the edge, the future that serves a request on a client connection is boxed on its own (`serve` in `muru-edge`), so its 19 KB go back when the response head is made; hyper otherwise keeps the room for it in the connection for as long as the connection is open. Together these take an open event stream from 57 KB of resident memory in the edge to 37 KB, and an idle keep-alive connection from 39 KB to 26 KB (4,000 of each, Linux, arm64). hyper's own first read and write buffers, 16 KB and 8 KB, are not settings and are left. The future goes into what wraps it as a box, since an async block that captures a future and awaits it has room for it twice (issue 1552). In the worker, the head of a request is decoded into one place that every step shares, and the steps that serve a WebSocket and gRPC are boxes of their own, since the connection's task otherwise had room for several copies of the head, and for the largest of those steps, whatever it served: the task went from 8.8 KB to 4.7 KB (issue 1562). In the edge, the access log record of a request in progress is a box, for the same reason: what a response being sent holds of its own went from 6.4 KB to 1.7 KB (issue 1563). Issues 1561 to 1563 took an open event stream from 33 KB in the edge and 31 KB in its worker to 22 KB and 19 KB, a request that waits in the application from 48 KB and 31 KB to 36 KB and 19 KB, and one that waits in the edge for a worker from 41 KB to 38 KB (2,000 of each, Linux, x86_64, two builds with profile-guided optimization). Between the same two builds, the edge's CPU for a small request was 2% lower, and it and the worker's were within the variation between runs for larger responses and request bodies and for WebSocket messages. An open WebSocket is read through a buffer of 16 KB (`READ_BUFFER` in `muru-edge`'s `websocket.rs`) in place of the library's 128 KB, which with a smaller relay task took one from 167 KB in the edge to 37 KB (issue 1553, 2,000 of each, Linux, x86_64), and with the link's buffer given back it is 30 KB. Between two builds with profile-guided optimization, the edge's CPU for a message was 17% lower at 32 bytes and 1 KB, 7% lower for a client sending 64 KB, and within 2% for 64 KB echoed and for 1 MB. A buffer of 4 KB, tried in a plain release build, would save another 10 KB, but took 21% more CPU than 128 KB did for a client sending 64 KB and 60% more at 1 MB. The library's buffers, one each way, grow to the largest message carried and never shrink. A second after the last message larger than `READ_BUFFER`, the edge therefore puts a new WebSocket over the same connection, at a point where the client's stream stands between two messages, all it has sent has been taken from the library and nothing is left to send (issue 1557). glibc keeps much of what is freed so, and `malloc_trim` is called on a blocking thread for it, no more often than every 5 seconds (`heap.rs`). 400 WebSockets that had each echoed 500 KB then held about 45 KB each, where they had held 1.1 MB. What it costs is that the buffers are grown again when large messages come after a quiet time: with 200 WebSockets echoing 500 KB each within a second, every 6 seconds, the slowest 1 in 1,000 of the small requests beside them took 9.5 ms where they had taken 2 ms, which is what the first such burst cost before too. Messages that follow each other within the second cost the same as they did.

- **Idle connections are closed, all but a few (issue 1369).** A worker's pool is a stack: a request takes the connection put back most recently, so the connections the load does not need sink to the bottom, oldest first. Every 10 s each worker's pool is looked through once (one task for a worker, no timer for a connection), and the connections that have been idle for 60 s are closed, all but 4 of those idle at that moment. So the pool follows the most requests the worker had at once in the last minute, with 4 to spare: steady load reopens nothing, since the connections it uses are never idle for a minute, and after a burst the descriptors and read buffers of both ends are given back within 70 s, where they were held for as long as the worker lived. A minute is long beside the gaps in ordinary traffic and what a connection opened again costs, a Unix socket connect and a HELLO exchange, is counted and timed (section 11.1); 4 covers the first requests after a quiet time. Neither is a setting. The connections are taken out of the pool under its lock and closed after it is let go, so a request either takes a connection before the sweep sees it or does not find it, and never has one closed in its hands. The worker's side sees the end of the stream between requests and ends that connection's task, as it does for any connection the edge closes. A routing that keeps a worker keeps its pool and the sweep with it; the sweep ends when the last routing lets the worker go, which closes what is left.

- **Details fixed by the implementation.** A worker has 5 s to answer HELLO on a new connection, since one that is stopped or frozen accepts the connection and never answers. The edge connects to every worker a snapshot names that it has no connection to before it replaces the last one; a worker that cannot be connected to, or does not answer in time, is left out of its pool and the snapshot is applied without it, so one stopped worker does not hold up routing changes for every application. The edge's answer names each such worker, and the daemon records it as a `worker.unreachable` event and replaces the worker at once, as a forced restart does. The daemon waits at most 30 s for an edge to apply a snapshot. The daemon pushes a snapshot for a host's announcement of its worker sockets only when the announcement changes them: the host's first on a new control connection repeats what the daemon read from the run directory when the release started, just after a deploy answers, and is acknowledged as it stands. On an apply the edge keeps its connections to a worker the routing being replaced already had, found by its socket within the same release, with its slots and the requests on them as they stand, and connects only to the workers new to the routing: the HELLO wait applies to those alone, a worker that is slow to answer cannot be put out of a routing that did not change it, and the connections of a worker that left the routing close as the requests on them finish. A new edge process has nothing to keep and connects to every worker.

## 5.2 Frames and messages

Every frame is a six byte header followed by its payload: a 32 bit little-endian payload length, a kind byte and a flags byte. Payloads are at most 16 MiB. Structured payloads are protobuf messages from muru.worker.v1; BODY and MESSAGE payloads are raw bytes.

| Kind | Number | Direction | Payload | Meaning |
| --- | --- | --- | --- | --- |
| HELLO | 1 | both | Hello | Version and capabilities, once per connection in each direction, worker second |
| REQUEST | 2 | edge to worker | RequestHead | Opens a request. END flag when there is no body |
| BODY | 3 | both | bytes | One piece of a request or response body. END flag on the last piece |
| RESPONSE | 4 | worker to edge | ResponseHead | The final response head. END flag when there is no body. Status 101 accepts a WebSocket |
| END | 5 | both | End | Ends a body when no BODY frame carried the END flag. Carries trailers, or an error when the body is incomplete. Sent in place of RESPONSE when the application failed before producing a head, with the reason and detail the edge's error page shows (section 4.12) |
| ABORT | 6 | edge to worker | Abort | The edge has no more use for the request: the client has gone, or the response ended before the request body did (section 5.5) |
| CONTINUE | 7 | worker to edge | empty | The application has started reading the request body, so the edge may send 100 Continue (section 4.6). Sent only when the request head says the client is waiting for it |
| MESSAGE | 8 | both | bytes | One WebSocket message. TEXT flag for text, otherwise binary (section 5.6). On a gRPC call, one whole gRPC message (section 6.13) |
| CLOSE | 9 | both | Close | Closes a WebSocket with a code and reason (section 5.6) |
| INFORMATIONAL | 10 | worker to edge | ResponseHead | A 1xx response before the final head, for example 103 Early Hints. Phase 2 |
| FILE | 11 | worker to edge | FileHint | The response body is a range of the file whose descriptor is attached to the frame, or with the PATH_HINT flag a file the worker opened for a path hint (section 5.7). Phase 2 |
| DETACH | 12 | worker to edge | Detach | The request moved from an application thread to the event loop, or back, so the edge counts it against async slots or slots accordingly (section 6.14) |
| RECORD | 13 | worker to edge | WorkerRecord | The worker's part of a development run's request record, after the response's end, sent only when the request head asked for it (section 11.7) |
| STOPPING | 14 | worker to edge | empty | The worker is stopping and takes no more requests on the connection, which it closes. A request the edge wrote on it that has had no frame of a response was not started (section 5.3) |
| TOTALS | 16 | worker to edge | End | What the worker measured the request waiting for, before the frame whose END flag ends the response; a response that ends with an END frame carries the same fields there (section 5.3). Sent only to an edge whose HELLO says `totals` |
| HOLD | 15 | worker to edge | Hold | A debugger holds the request at a breakpoint, or has let it go: the edge stops the request deadline's clock, and after the response head the response idle timeout's, while it is held (section 5.5). Sent only to an edge whose HELLO says `holds` |
| PROGRESS | 17 | worker to edge | Progress | How far the request has got in its worker: its stage, its stretches so far, its application thread and that thread's CPU time for it. First once the worker has had the request for 200 ms with no response head yet (section 5.5). Sent only to an edge whose HELLO says `progress` |

Flags: END (0x01) on the last frame of a direction; TEXT (0x02) on a text MESSAGE; MORE (0x04) on a MESSAGE frame of a WebSocket that is a piece of a message and not its last (issue 1171): a message larger than 4 MiB crosses the link as frames of that size with MORE and a last one without it, the TEXT flag on each, since a frame's payload is bounded at 16 MiB and a message may be larger. The receiver puts the pieces together before anything sees the message. A gRPC message is always one frame.

The messages, with the exact definitions in proto/muru/worker/v1/worker.proto:

- **Hello:** protocol_version, worker_type (wsgi or asgi: the side the default mount runs on), slots (0 when nothing the worker serves runs on its shared threads), async_slots (0 without an event loop), websockets (the mounts that accept websocket scopes: ASGI mounts and WSGI mounts with handoff = 'asgi'), files, max_message_size, and the gRPC methods the worker's mounts registered, each with its mount and whether its requests and responses stream (section 6.13), and every named mount, each with the side it runs on and, when it has slots of its own, its reserved slots and the most requests it runs at once (section 6.7), and for an ASGI mount the threads its handoffs to WSGI run on (section 6.14). A mount the worker does not name is counted against the default mount's side. `worker` is its index within its group and `pid` its process ID (issue 1452): the edge keeps the pid with the connection, since a worker that starts again may listen where the one before it did, and puts it beside the index on each request it dispatches there. The edge sends its version, and `holds`, `totals` and `progress` for the frames it takes that an older edge would not know.

- **RequestHead:** protocol version, request id, method, scheme, raw path and query as bytes, ordered raw header pairs, resolved client, server and original proxy peers, TLS details, mount, script name, route, release, deadline, content length when declared, whether the body was buffered, the body size limit in effect, the internal redirect context, host captures, upload references, the precheck flag, the client's HTTP version, the scope (http, websocket or grpc), and whether the request borrowed a thread of the shared pool for a mount with threads of its own (section 6.7), and dispatched_mono_ns, the edge's reading of the monotonic clock as it writes the head (section 5.3).

- **ResponseHead:** status, ordered headers, flush policy override, and where the worker's part of the request went before the head (section 5.3): transit_us, pickup_us, gil_us, prepare_us, loop_us and handler_us, each a stretch in microseconds and absent when it did not happen, head_sent_mono_ns, the worker's reading of the monotonic clock when the application produced the head, and thread, the index among the worker's application threads of the one that ran the request, absent when it ran on the event loop alone (issue 1408).

- **End:** trailers, an error string when the body is incomplete, and what the worker measured the request waiting for (section 5.3): gil_wait_us and gil_waits, gc_pause_us and loop_held_us, and its CPU time, cpu_us, each absent where it does not apply. In place of a response head: the Appendix C.3 reason (app_error) and a detail string, the traceback, which the edge shows only in development mode.

- **Abort:** a reason, for logs.

- **WorkerRecord:** the worker's part of a development run's request record (section 11.7): the thread, the times from taking the request to start_response, the first and last body bytes and the application's end, the body's bytes and source, whether the edge sent a file, the outcome, the exception and its traceback, and the request's log records. Hello's `records` says the worker sends it, and RequestHead's `record` asks for it.

- **Close:** a WebSocket close code (1000 when the application gave none) and reason. **FileHint:** offset and length within the attached descriptor; the END flag on the frame ends the body with the range, otherwise body frames follow it. **Detach:** the side the request moved to, threads or the event loop. **Hold:** whether a debugger holds the request now or has let it go; Hello's `holds`, which the edge sets, says it takes the frame, as its `totals` says it takes TOTALS.

Phase 0 implements HELLO, REQUEST, BODY, RESPONSE, END and ABORT. The others are reserved so that kind numbers are fixed now.

## 5.3 Request flow

```mermaid
sequenceDiagram
  participant C as Client
  participant E as Edge
  participant W as Worker Rust layer
  participant T as Python thread or event loop
  C->>E: request head
  E->>E: route, choose release, group and worker, take a pooled connection
  E->>W: REQUEST
  W->>T: hand to an application thread, or the event loop
  C->>E: body
  E->>W: BODY frames, then END
  T->>W: wsgi.input read or receive() pulls pieces
  T->>T: application runs
  T->>W: response head and body chunks
  W->>W: coalesce small chunks
  W->>E: RESPONSE, BODY frames, END with trailers
  E->>C: response
  E->>E: connection back in the pool
```

A connection is idle again when both directions have ended: the request direction with END, the END flag or ABORT, and the response direction with END or the END flag, followed by a RECORD frame when the request head asked for one (section 11.7). The edge reads that frame before it returns the connection to the pool, waiting up to 10 s for it, since with a declared Content-Length the body can end before the application's close() returns; a connection whose RECORD does not come is closed. Either side closing the connection abandons the request on it; the edge answers the client with 502 if no response head has been sent, and the worker stops the application's iteration.

- **Every response head says where the worker's part of the request went (issue 1288, ADR 0138).** The edge's `application` time runs from the request head being written to the response head being read, so it holds the two crossings of the link and the waits inside the worker as well as the application. The worker takes one reading of the monotonic clock at each step it already handles, keeps them in atomics on the request (`Timing`, crates/muru-py/src/timing.rs), and reports the stretches between them on the response head, for every request and not only a recorded one. The edge adds the stretches it times itself and exports each as a phase of muru_request_phase_seconds (section 11.1).

  | Phase | From | To | Measured by |
  | --- | --- | --- | --- |
  | edge | the request arriving, or for a sub-request or a later hop of an internal redirect, the hop beginning | the edge starting to wait for a slot, the first time | edge |
  | transit | the edge writing the request head (dispatched_mono_ns) | the worker having decoded it (`Shared::request_started`) | worker, from the edge's reading |
  | pickup | the worker having decoded the head | a thread starting the request: the WSGI pool's thread taking the job, or the thread that starts ASGI requests (section 6.6) being there for it, which it is as it wakes, as it goes back for more, and while it waits for the GIL already | worker |
  | gil | that thread being there | the thread holding the GIL | worker |
  | prepare | holding the GIL | the application being called (WSGI), or the scope being built (ASGI), those of the requests started with it included | worker |
  | loop | the scope being built, for the loop's queue | `_serve` first running on the loop, which calls the channel's `running()`; an ASGI request, and one handed from WSGI to ASGI (below) | worker |
  | handler | the application being called | the application producing the head: for WSGI where PEP 3333 has the head go, at the first output or the iterable's end (`StartResponse::ensure_head_sent`), for ASGI the `http.response.start` message (`Channel::enqueue`) | worker |
  | return | the head being produced (head_sent_mono_ns) | the edge having read the RESPONSE frame | edge, from the worker's reading |
  | body | the edge having the response head | the request's total ending | edge |

  The stretches are contiguous, so transit through return add up to `application`, short of the microsecond each is truncated to and the edge's encoding of the head. The handler ends on the application's thread, not when the link's task takes the head off its channel, and return starts at the same reading, so the task's wake is in return, which is Muru's own. Both processes read `clock_gettime(CLOCK_MONOTONIC)` (`muru_proto::clock`), since `std::time::Instant` cannot be sent between processes; a difference that is negative or longer than a minute says the readings were not of one clock, as for a worker in a time namespace of its own, and transit or return is then left out. A request handed across (section 6.14) keeps the marks of the interface it started on, and its handler runs until whichever side produces the head. One handed from WSGI to ASGI then waits for the event loop as an ASGI request does, and that wait is its `loop` stretch (issue 1377): from `handoff()` calling `call_soon_threadsafe` (`Timing::handed_to_loop`) to `_serve` first running, taken out of its handler, which is the view before the wait and the ASGI application after it, so the stretches still add up. The worker counts it among the requests waiting for its loop (section 7.3) from the same moment until its task starts. Until then the wait was in `handler` and the count did not see it. A head the worker did not produce from an application's, as a gRPC call's, carries no stretches; an END in place of a head (the application failed first) carries none either.

  ```mermaid
  sequenceDiagram
    participant C as Client
    participant E as Edge
    participant W as Worker link runtime
    participant T as Worker thread
    participant L as Event loop (ASGI)
    participant A as Application
    C->>E: request head
    Note over E: edge: route, choose release, group and worker
    Note over E: queue: wait for a worker slot
    rect rgba(127, 127, 127, 0.15)
      Note over E,A: application phase of muru_request_duration_seconds
      E->>W: REQUEST, with dispatched_mono_ns
      Note over E,W: transit
      W->>T: hand the request to a thread
      Note over W,T: pickup
      Note over T: gil
      Note over T: prepare
      alt WSGI
        T->>A: call the application
      else ASGI
        T->>L: put it in the loop's queue
        Note over L: loop
        L->>A: call the application
      end
      Note over A: handler
      A->>W: response head
      W->>E: RESPONSE, with the stretches and head_sent_mono_ns
      Note over W,E: return
    end
    E->>C: response head
    A->>E: BODY frames, then END
    Note over E,A: body
    E->>C: rest of the body
  ```

- **Every response's end says what the request waited for (issue 1289, ADR 0139).** The stretches on the head end at the head, and a request goes on waiting after it. The request's `Timing` also sums, in atomics, what the worker measures on its behalf up to its end, and the worker reports the totals with the last frame of the response: gil_wait_us and gil_waits, the request's waits for the GIL where the worker hands the interpreter back to application code, which is as a thread takes it (the gil stretch), absent on a build without a GIL; gc_pause_us, the time of the collections that ran in the worker between the request head being decoded and the response's end (section 11.1); and loop_held_us, for a request that ran on the event loop, its waits for the loop to run its task: the loop stretch, and from each wake the link puts in the loop's queue (section 6.6), for a `receive()` that was waiting or a `send()` that waited for room, to the loop running it, the loop's own wait for the GIL included. A wait for the GIL that the interpreter imposes in the middle of the application's own bytecode is not the worker's to see. The GIL figures are therefore a sign of contention and not the time lost to it: a WSGI request is handed the interpreter once, so its gil_wait_us is its gil stretch. A response that ends with an END frame carries the totals in it. Most end with the END flag on a RESPONSE, BODY or FILE frame, which has no room for them, so the worker writes a TOTALS frame, an End message with the totals alone, immediately before that frame and in the same write where the frame is small; before, not after, because the edge completes the request's record as it reads the frame that ends the response. An END in place of a head carries them too. The edge reads TOTALS wherever it reads a response, takes the totals into the request's record and exports each as a histogram (section 11.1), and ignores the frame on a response it drains. The worker sends none of this to an edge whose HELLO does not say `totals`, to which the frame would be one out of place. The totals stop at the response's last frame: what a WSGI application's close() waits for after a response of declared length is not in them.
- **Every response's end says the CPU time of its application thread (issue 1453).** cpu_us, with the totals, is the user and system time the request's application thread used from taking the job, before its wait for the GIL, until the response ended. The thread reads its own CPU clock at both ends, so it reads it before it hands over what ends the response: the head of an empty response or of one a path hint answers, the piece of the body that fills the declared Content-Length, a file, a failure, and otherwise when the application's iterable is done and closed. A request handed from one interface to the other has the sum of its times on application threads. It is absent, and not 0, for a request that has been on none, which includes every gRPC call. A request the worker abandons (section 7.6) is read from outside its thread, as PROGRESS does (section 5.5). A request whose worker is killed, or whose client goes, leaves no totals; its record has the last cpu_us of a PROGRESS frame, when there was one. What threads and processes the application starts use is on clocks of their own and is not counted. Each application thread also keeps how long requests have held it and the CPU time they have used on it, `close()` included, and the worker's report each second adds them up over its threads, the requests they have now included (`threads_held_us` and `request_cpu_us`, section 11.1). Neither needs the interpreter. An edge that is told not to have the figure (section 11.1) sets no_cpu on the request's head, and the worker then reads no clock for the request and gives neither cpu_us nor the cpu_us of a PROGRESS frame. The request says it and not HELLO, so a change is in force for the next request and not for the next connection, and a worker of an earlier version, which does not know the field, says what it always did.

- **A worker that stops says so (issue 986, ADR 0089).** A worker told to stop takes no more requests. On each link connection it writes STOPPING and closes: at once on one with no request, and after the response, and the RECORD frame where one was asked for, on one that has a request. The edge keeps connections to a worker idle between requests and does not read them while they are idle, so it may write a request to one in the moment the worker stops; it then reads STOPPING where the response head would be, which says the request was not started, where a connection that only closed says nothing of how far the request got. The worker decides by one flag (`Shared::stop_link`): a connection waits for a request's first bytes or the flag, the flag first, and looks at the flag again once it has counted itself busy with the request, so the worker either waits for that request as one in flight or the connection answers STOPPING. A request no thread would take, the pools having closed, is answered STOPPING too. The worker keeps its runtime up to half a second at the end, within its stop budget, while a connection has still to write the frame. What the edge does with it is in section 4.8. An edge from before the frame takes it as a worker that failed, as it took the closed connection.

## 5.4 Streaming and flush policy

Each yielded WSGI block or ASGI body message becomes a BODY frame unless it is coalesced. There is no per-chunk acknowledgment; the socket buffer is the only credit. Each side asks for a 256 KiB send buffer on the link, the worker on its listening socket, whose accepted connections take it, and the edge on the socket it connects; on a Unix stream socket only the sender's send buffer limits what is written before the writer waits, and macOS starts it at 8 KiB. Small chunks are coalesced in the worker before framing, because per-frame CPU and syscalls dominate for tiny yields:

| Setting | Default | Meaning |
| --- | --- | --- |
| flush | coalesce | immediate sends every block as a frame |
| coalesce_min_bytes | 16 KiB | flush when this much is buffered |
| coalesce_max_delay | 10 ms | flush this long after the first buffered byte |
| first_block | immediate | head and first block go out at once, in one write |

A Rust timer flushes independently of the Python thread, which satisfies PEP 3333's requirement that buffering never stops transmission while the application computes its next block. text/event-stream responses and responses marked with X-Accel-Buffering: no always flush immediately. The edge writes frames to clients without delay, merging queued frames into vectored writes when the client is slow. A BODY frame of more than 64 KiB is passed on in pieces of up to 64 KiB as they arrive, so the edge writes to the client while the worker is still sending; a client that goes away part way through one leaves the edge to read the rest of the frame before draining the response. A response the edge has no use for, after an internal redirect, an error page in its place, a file hint by path or a client that went away, is drained to its end so the connection goes back to the pool, each BODY frame's payload skipped through the reader's buffer rather than held.

What the application has sent and the link has not taken yet waits in the worker, bounded by its size (issue 1554, `crates/muru-py/src/outgoing.rs`). A request's queue has room for 256 KiB, in which each piece takes its length and a small one at least 8 KiB, so that it holds 32 small pieces or 4 of 64 KiB. A larger piece waits for the queue to be empty. The queue held 32 pieces of any size before, 1.6 MB for each slow client with pieces of 64 KiB; it is now about 0.46 MB with the piece being written and the one the application waits with. Once the queue is full the application goes on when half of it is free, so that it is woken for several pieces at once: small pieces from WSGI cost the worker 18 to 34% less CPU than with a wake for each, and with pieces of 64 KiB and more a response costs it 4 to 10% more than with the longer queue. A queue of 64 or 128 KiB cost 20% and more there. WebSocket and gRPC messages go through the same queue. What the worker itself says of a request, that a debugger holds it, that its body is being read or that it was given up, is queued whether or not there is room.

When the application declares a Content-Length, the worker sets the END flag on the BODY frame that completes it and discards anything the application produces beyond it. Without a declared length, a bare END frame follows the last piece.

## 5.5 Cancellation, aborts, deadlines and backpressure

- **Client disconnect.** The edge sends ABORT on the request direction and keeps the connection. ASGI applications receive http.disconnect. WSGI applications see an empty read on wsgi.input, an error on the next response write, and their iteration is stopped after the current block. The worker finishes its response direction with END as usual, which the edge reads and discards, and the connection is idle again.

  - *The place in the worker (issue 1510, ADR 0158).* The request holds its slot until then: its thread or task is as busy as before, and a slot given back sooner sends the next request to wait behind it in the worker, where neither the queue timeout nor the queue's metrics see it. The read half of the connection is held by a guard while the edge waits for the head (`link::Awaited`), and dropping it, which is what hyper does with the request of a client that has gone, starts a task that sends ABORT and reads to the END. There is no limit on its wait for the head. A request that never ends keeps its thread for as long, and the hard timeout, which replaces the worker, closes the connection. After the head the response idle timeout bounds each wait, as for any response that is drained.

  - *After the head (issue 1512).* A response body dropped before the client has had all of it is told of in the same way, which is what ends an endless one. hyper also drops a body once its declared length is written, and at once for a HEAD request, a 204 or a 304, and the edge drops that of a sub-request it made itself. None of these is a client that left, and no ABORT is sent.

  - *A request not yet started.* A worker that has the ABORT before the application has the request does not start it. A WSGI request is looked at as a thread takes it, and one on the event loop as its task first runs. It ends with END and the reason `client_gone`.

  - *In the middle of a frame.* The wait may be dropped with part of a frame read, so what has arrived of it is kept apart from the wait (`frame::Reading`) and the task goes on from there.

- **Response before the body has been sent.** As soon as the response has ended, the edge stops sending BODY frames and sends ABORT instead, so a large upload answered immediately does not cross the link. What the worker had already accepted is discarded, and once the response is complete the worker reads the request direction to its ABORT or END, discarding it, however much the application left unread. Whether the client connection can be kept alive is decided by the edge (section 4.6).

- **Request body on demand.** The worker reads BODY frames into a bounded queue that wsgi.input and receive() pull from. When the application does not read, the queue fills, the worker stops reading the socket, and the edge stops reading from the client. The response direction is unaffected, so an application that writes before it reads cannot deadlock against a client that is still uploading.

- **CONTINUE** lets the worker say that the application has started reading (its first read of wsgi.input, or its first receive() call), so the edge can hold 100 Continue until then for streamed bodies and never send the body at all when the application rejects first. The request head's expect_continue field tells the worker the client is waiting, so no frame is spent otherwise.

- **Deadlines.** The deadline in the head bounds queue wait, and timeouts in section 7.6 handle stuck requests. A request past its deadline before the head is answered 504 and then given up as one whose client has gone: ABORT, and its slot held until the worker is done with it.

- **A request held at a breakpoint (issues 1276 and 1283, ADRs 0135 and 0136).** A person at a debugger is not the application being slow. When `breakpoint()` stops a request that has a thread of its own, the worker sends HOLD with `held` set on the request's connection, and HOLD with it clear when the wait ends with nobody attached or the session that took the breakpoint ends (section 11.7). The edge fixes the deadline when it dispatches the request and enforces it on its wait for the response head; while a request is held that wait has no deadline, and when it is let go the time it was held is added to the deadline, so the clock runs only while the application does (`link::held_deadline`). A second frame that says what the first said changes nothing. Once the head has come the deadline no longer applies and the response idle timeout does, a bound on each wait for a body frame: a request held as its head arrives is still held, HOLD frames among the body frames hold it and let it go, and the edge's wait for the next body frame has no timeout while it is held and the whole timeout again once it is let go (`BodyState::held`); a response being drained ignores the frame. The worker sends the frame until the response ends, though not on an upgraded connection or after a path or descriptor hint, and only to an edge whose HELLO set `holds`, so an edge that does not know the frame is never sent one. A request on the event loop has no thread of its own and is not held: its deadline runs on, as its soft and hard timeouts do. The wait is bounded by the worker: the breakpoint's timeout, and the session's limits of an hour in all and ten minutes without a line. It applies under `muructl run`, `muructl serve` and the daemon alike.

- **How far a request has got (issues 510 and 1451, ADR 0153).** The response head says where the request's time went and which application thread ran it, which is too late for a request that is stuck. So a worker sends PROGRESS on the request's connection, first when it has had the request for 200 ms and has produced no head, for WSGI and ASGI requests alike. Most requests are over by then and cost no frame.

  - *What it says.* The stage, by the names of the phases (section 5.3): `pickup`, `gil`, `prepare`, `loop` or `handler`. Each stretch that is over, as the head has it. The thread the request is on, if it is on one, with the CPU time that thread has used for it. When all this was read. Each frame is the whole of it and replaces the one before. The stage is said outright, since a missing stretch can also be one the request does not go through. `gil` and `loop` are the first wait only: `handler` says that the application has started and not that it is running at this moment.

  - *When it is sent again.* As the stage or the thread changes, until the head. And while the request is on an application thread, at 500 ms, 1 s and every second from then, each with a new reading of the CPU time, after the head too, since a request can be stuck producing its body. Two readings tell a request that computes from one that waits. A request on the event loop is not told of again for its own sake: there may be thousands of them, and the loop's CPU time is not one request's.

  - *Who sends it.* One task on the link's runtime, which never needs the interpreter, looks over the worker's table of requests in flight (`Shared::tell_progress`, with the schedule of each request in `progress::Told`). The next look is when the first request comes due, at least 25 ms and at most 200 ms after the last: about five a second under load of quick requests, up to forty while a request that has been told of is held up before `handler`, and none while the worker has no request. Stages that pass between two looks make one frame.

  - *The CPU time.* The thread notes its CPU clock as it takes the job (`cpu::ThreadClock`), and the task reads that clock from outside: `pthread_getcpuclockid` on Linux and `thread_info` on macOS. A thread that ends says so under the clock's lock first, so the clock of a thread that is gone is never read. Threads and processes the application starts are not counted. A request handed to the event loop keeps what it used on its thread.

  - *Order.* The frame goes through the request's own output channel, put there under the table's lock, which a handoff to the event loop takes before it sends DETACH, so no PROGRESS that names the thread follows the DETACH. One frame of a request at most is on its way at a time, and a channel that is full, whose client takes the response slowly, leaves it for a later look. DETACH alone says which side a request is on. After a handoff from WSGI the stage goes from `handler` to `loop` and back; after one from ASGI it stays `handler`, whose second wait for a thread is not timed.

  - *At the edge.* The frame replaces what the listing has of the request, the head adds the stretches it carries, and STOPPING makes the edge forget all of it. A PROGRESS frame is no sign that a response goes on, so it does not begin the response idle timeout again, nor that of a gRPC call.

  - *Versions.* A worker sends the frame only on a connection whose HELLO set `progress`. It is kept for each connection and not for the worker, since while one edge takes the place of another both have requests there and the earlier may not know the frame. An edge with an older worker has the thread and the stretches from the head alone.

- **Response backpressure.** Response writes from Python block on a bounded channel with the interpreter released; the channel drains into the socket, the socket into the edge, and the edge into the client at the client's speed. Nothing is buffered without bound on either side.

## 5.6 WebSockets

Upgrades are accepted at the edge (HTTP/1.1 Upgrade and HTTP/2 extended CONNECT) when the worker declares websockets in HELLO; otherwise the request is sent as an http scope and the application answers it as it likes. A WebSocket uses one pooled connection for its whole life.

- The REQUEST carries scope websocket. The application accepts with a RESPONSE of status 101, naming a subprotocol in the usual header, or declines with any other RESPONSE and body, which the edge sends to the client as the answer to the upgrade (the ASGI websocket.http.response extension).

- After the accept, each message is one MESSAGE frame, or the frames of its pieces (MORE, above), text or binary by the TEXT flag, in either direction. A message from the client larger than the socket's `websocket_max_message_size` (section 4.18) is rejected at the edge with close code 1009: the limit is the edge's to enforce for each path, so a worker's HELLO declares the largest max_message_size there is and takes whatever the edge lets through. Either side ends the socket with CLOSE carrying a code and reason; each side sends exactly one, and the connection is idle again once both have. Edge to worker, CLOSE is websocket.disconnect; worker to edge, it is the application closing. The edge sends 1001 on drain. When the edge ends a socket itself in the middle of what the client is sending (1009, 1002 for a protocol failure, 1007 for text that is not UTF-8), it reads away what still arrives, following the frames, and ends the connection once the client's own close frame has arrived, the client has hung up or response_idle_timeout has passed.

- The edge owns the wire protocol: handshake, masking, fragment reassembly, ping and pong (section 4.18). The worker sees only whole messages.

- A WebSocket runs on the event loop, so its handshake and the open socket count against the loop's concurrency, or its mount's own, and never against a thread. On a mount that sets max_connections (section 6.7), an accepted WebSocket gives its request slot back and counts only against the mount's open sockets, so held sockets cannot stop ordinary requests; without that bound an open socket keeps its slot for its life. A WebSocket on a WSGI mount is a request handed to ASGI (section 6.14), which moves from the thread count to the loop's with DETACH.

- Back-pressure is per socket: a slow client stops the edge reading that connection, which blocks the application's send() for that socket and nothing else.

- The times of an open socket (section 4.18) are counted from what is heard and not from what the edge last did (issue 1559): `websocket.idle_timeout` from the last thing the client sent, its answers to pings included, and response_idle_timeout, which bounds the rest of a close once one side has begun it, from the last thing either side sent. What the edge spends passing something on is left out, since it listens to no one meanwhile. A write to the client has `websocket.idle_timeout` too, from when the client last took something: past that the client is taken to have gone, and the application gets 1006.

## 5.7 Descriptor passing

File descriptors travel on the link itself, attached with SCM_RIGHTS to the frame that refers to them, so no correlation is needed: the descriptor arrives with the first byte of that frame. Both sides read the socket with recvmsg and a control buffer, since a plain read would discard an attached descriptor.

- **Worker to edge:** FILE frames for wsgi.file_wrapper and the ASGI pathsend and zerocopysend extensions (sections 4.9 and 6.5). The worker sends a duplicate of the open descriptor with an offset and length, closes its own copy, and the application thread is free. The edge sends the range to the client itself.

- **Path hints opened by the worker** (section 4.9, ADR 0071): a response head whose path_hint says the hinted file was opened is followed by a FILE frame with the PATH_HINT flag (0x04) whose descriptor is the file, offset and length 0, and, when the worker found a precompressed variant, a second such frame whose FileHint names the variant's encoding (br, zstd or gzip); the last carries END. The edge serves the file with static-file behavior rather than a range the application chose. A hint that was refused or found nothing is a head with END and no FILE frame. The request head's precompressed field lists, for GET and HEAD, the encodings the edge would serve a variant in, in its order.

- **Edge to worker:** offloaded upload files (section 4.11) attached to the REQUEST frame, matched to the upload references in the head by order. Each UploadRef carries the ref, the form field (empty for a raw upload), the client's file name and content type, the size, the digests by algorithm and, where the spool file has a name, its path. One message carries at most 64 descriptors, so a request with more spreads them over its first bytes, one message each.

The channel works across container boundaries because both sides share the kernel. Log pipes are passed by the daemon when it spawns the host, not on the link.

## 5.8 Versioning

The protocol has a major and minor version, announced in HELLO by both sides and repeated in every request head. A HELLO whose major version differs is refused and the connection closed; the daemon supports the current and previous minor versions of the current major version. New fields and new frame kinds are additive within a major version, and a receiver ignores frame kinds it does not know only where the specification says it may. A mismatch outside the window fails the release at start-up with a clear message, never at request time.

## 5.9 Control plane

Status, drain, log reopening, log levels, stack capture and precheck mode use the Worker gRPC service (Status and Control) on a second Unix socket per worker, served from phase 2 when the daemon exists. gRPC suits this side: few calls, typed, self-describing, with deadlines and status codes, and no per-request cost. The request link never carries control traffic, and the control plane never carries requests. A worker that is told to drain stops accepting link connections and finishes the requests it holds.
