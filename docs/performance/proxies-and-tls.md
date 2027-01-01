# Proxies and TLS: what each adds to a request

A site on the internet has something in front of its Python code that does
TLS and holds clients' connections: a proxy such as nginx, or the server
itself. This page measures what each way costs. nginx is put in front of
every server in four arrangements, then TLS is added, and then each server is
measured [as it would be deployed](#as-each-server-would-be-deployed).

[Throughput](throughput.md) has the same servers with nothing in front of
them, and says how each was run.

## The arrangements measured

gunicorn's documentation strongly recommends running it behind a
proxy, and names nginx. uvicorn's recommends nginx in front of it for
resilience, over a Unix socket. Any server can also end up behind one: a
load balancer, a Kubernetes ingress, or an nginx that serves several sites
on one machine. A proxy reads each request and sends it on, so it adds its
own cost to every request, and it changes how requests reach the server's
worker processes.

Muru needs no proxy, and is measured behind one all the same, since a site
may have one for other reasons. nginx was arranged four ways:

| Arrangement | How nginx reaches the server |
| --- | --- |
| Unix socket, keepalive | over a Unix socket, keeping up to 64 connections open between requests (`keepalive 64`, with `proxy_http_version 1.1` and an empty `Connection` header) |
| Unix socket, connection per request | over a Unix socket, with a new connection for each request |
| TCP, keepalive | over loopback TCP, keeping connections open as above |
| TCP, connection per request | over loopback TCP, with a new connection for each request |

Which of them you have depends on nginx's version as well as its
configuration. Up to 1.29.6 it opens a connection for each request unless
told otherwise. From 1.29.7 it keeps connections open by default. The example
in gunicorn's documentation leaves it to nginx, and the one in uvicorn's asks
for connections to be closed, whatever the version.

nginx 1.28 ran 6 worker processes on the servers' cores, and its CPU is
counted with the server's. gunicorn listened with `--bind unix:PATH`,
uvicorn and Granian with `--uds PATH`, and Muru's daemon on a
[Unix socket listener](../howto/behind-a-proxy.md#a-proxy-on-a-unix-socket).

## Hello world behind nginx

The three tables below are for a handler that returns 14 bytes, with 4
workers and nginx in front of each server in each of the four arrangements.
The first table gives the most requests a second at peak, the second the
mean response time back to back, and the third the CPU used for each
request at peak, nginx's included. The first row of each is the server with
nothing in front of it, for comparison.

The servers shared 6 cores with nginx here, and had 5 in the first row,
where the load generator needed the sixth. So a peak behind nginx is
flattered a little against one without it, and the CPU for each request is
the fairer comparison.

```{image} ../images/performance/proxy-peak.svg
:alt: Peak requests a second for a 14 byte response, for each server with no proxy and behind nginx in four arrangements
:width: 100%
```

| Requests a second, peak (higher is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| No proxy | 45,600 | 17,700 | 194,900 | 58,600 | 108,100 | 147,100 |
| Unix socket, keepalive | 40,200 | 17,900 | 104,600 | 49,300 | 103,200 | 87,600 |
| Unix socket, connection per request | 30,100 | 13,100 | 64,200 | 35,700 | 43,800 | 53,900 |
| TCP, keepalive | 37,100 | 16,000 | 91,100 | 44,600 | 68,500 | 77,900 |
| TCP, connection per request | 21,400 | 11,100 | 32,500 | 23,300 | 22,200 | 29,700 |

| Mean response time, back to back (lower is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| No proxy | 0.12 ms | 0.19 ms | 0.06 ms | 0.14 ms | 0.08 ms | 0.07 ms |
| Unix socket, keepalive | 0.15 ms | 0.19 ms | 0.09 ms | 0.18 ms | 0.09 ms | 0.10 ms |
| Unix socket, connection per request | 0.20 ms | 0.26 ms | 0.14 ms | 0.22 ms | 0.15 ms | 0.15 ms |
| TCP, keepalive | 0.17 ms | 0.23 ms | 0.11 ms | 0.19 ms | 0.13 ms | 0.12 ms |
| TCP, connection per request | 0.27 ms | 0.34 ms | 0.22 ms | 0.29 ms | 0.23 ms | 0.23 ms |

| CPU time for a request, peak (lower is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| No proxy | 0.10 ms | 0.26 ms | 0.03 ms | 0.08 ms | 0.04 ms | 0.03 ms |
| Unix socket, keepalive | 0.13 ms | 0.30 ms | 0.06 ms | 0.11 ms | 0.06 ms | 0.07 ms |
| Unix socket, connection per request | 0.18 ms | 0.41 ms | 0.09 ms | 0.16 ms | 0.13 ms | 0.11 ms |
| TCP, keepalive | 0.15 ms | 0.34 ms | 0.07 ms | 0.12 ms | 0.08 ms | 0.07 ms |
| TCP, connection per request | 0.26 ms | 0.50 ms | 0.18 ms | 0.24 ms | 0.25 ms | 0.20 ms |

What the tables show:

- **nginx adds a cost to every request, so it takes the largest share from the
  servers whose own cost is smallest.** Granian WSGI answered 194,900 requests
  a second with nothing in front of it, 104,600 behind nginx over a Unix
  socket with connections kept open, and 32,500 over TCP with a connection for
  each request. Muru WSGI answered 45,600, 40,200 and 21,400.

- **Keeping connections open to a Unix socket is the cheapest way to connect,
  and a new TCP connection for each request the dearest.** With a pool of
  connections over a Unix socket, a request took at most 0.04 ms longer back
  to back than with no proxy. With a TCP connection opened for each it took
  about 0.15 ms longer, on every server.

- **For Muru, a pool of connections is worth having.** Over a Unix socket it
  took the peak from 30,100 to 40,200 requests a second under WSGI.

- **The gap at peak narrows.** With a TCP connection for each request, Granian
  WSGI answered 1.5 times what Muru did, and uvicorn slightly fewer than Muru
  ASGI. With nothing in front it was 4.3 and 1.8 times as many.

## Requests of uneven cost behind nginx

A proxy also changes which worker a request goes to. Behind nginx a server
sees nginx's connections and not the visitors'. A pool of them kept open is
cheaper for each request, and on gunicorn and uvicorn it holds fast requests
up more, because nginx sends a request on any idle connection whether or not
the process behind it is busy. Granian over a Unix socket was slow, at three
quarters load above all, and over TCP far less so. Muru, whose edge chooses a
worker for each request, measured much the same in all four arrangements.

[Behind nginx](load-balancing.md#behind-nginx) has the figures and what to
do about them.

## What TLS adds

A site is served over HTTPS, so something has to do the TLS work:
the server itself, or the proxy in front of it. These measurements were
made both ways. With no proxy, each server was given the certificate.
With nginx in front, nginx had the certificate and spoke plain HTTP to
the server over a Unix socket with connections kept open. The
certificate was self-signed, with an ECDSA P-256 key. A key of another type
[changes what a handshake costs](#the-type-of-key-the-certificate-has).

TLS costs in two places: a handshake when a connection opens, and the
encryption of what is sent over it.

**Encryption costs little.** Over connections that stay open there is
one handshake and then only encryption. The table gives the most
requests a second for the 14 byte response over 64 such connections:

| Requests a second, peak, connections kept open (higher is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| No proxy, no TLS | 45,600 | 17,700 | 194,900 | 58,600 | 108,100 | 147,100 |
| No proxy, TLS | 43,500 | 15,600 | 180,700 | 55,700 | 74,400 | 136,700 |
| Behind nginx, no TLS | 40,200 | 17,900 | 104,600 | 49,300 | 103,200 | 87,600 |
| Behind nginx, TLS | 36,900 | 18,200 | 88,300 | 44,700 | 88,900 | 74,200 |

With no proxy, Muru's peak fell by 5%, Granian's by 7% and gunicorn's by 12%.
uvicorn's fell by 31%, the largest change.

**Handshakes cost far more than the request.** Here every request came
on a connection of its own, so each TLS request carries a whole
handshake. The chart and table give the CPU the server used for each
request, nginx's included:

```{image} ../images/performance/tls-cpu.svg
:alt: CPU time for a 14 byte request on a connection of its own, for each server without and with TLS, with no proxy and behind nginx
:width: 100%
```

| CPU time for a request on its own connection (lower is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| No proxy, no TLS | 0.15 ms | 0.36 ms | 0.09 ms | 0.13 ms | 0.14 ms | 0.09 ms |
| No proxy, TLS | 0.36 ms | 1.31 ms | 0.27 ms | 0.38 ms | 0.67 ms | 0.27 ms |
| Behind nginx, no TLS | 0.17 ms | 0.24 ms | 0.12 ms | 0.15 ms | 0.11 ms | 0.12 ms |
| Behind nginx, TLS | 0.65 ms | 0.78 ms | 0.55 ms | 0.66 ms | 0.57 ms | 0.59 ms |

- **A handshake cost Granian 0.18 ms of CPU, Muru 0.21 to 0.25 ms, uvicorn
  0.53 ms and gunicorn 0.95 ms.** gunicorn sets up TLS afresh for each
  connection, loading the certificate and key again, and the others set it up
  once.

- **Behind nginx a handshake cost 0.44 to 0.54 ms whatever the server,**
  because nginx does the work.

**The peak in a deployed setup is nothing like the headline one.** Most
published benchmarks of small responses use no TLS, no proxy, and
connections that stay open for the whole run. The chart and table start
from that setup and end at two ways a site is really deployed: the
server doing its own TLS, and nginx doing it in front. From the second
row down, every request came on a new connection:

```{image} ../images/performance/tls-peak.svg
:alt: Peak requests a second for a 14 byte response for each server, from no TLS with connections kept open to TLS at the server and TLS at nginx with a new connection for each request
:width: 100%
```

| Requests a second, peak (higher is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| No proxy, no TLS, connections kept open | 45,600 | 17,700 | 194,900 | 58,600 | 108,100 | 147,100 |
| No proxy, no TLS, new connections | 31,300 | 12,300 | 44,700* | 35,300 | 23,600 | 44,400* |
| Behind nginx, no TLS, new connections | 27,800 | 20,700 | 41,800* | 31,400 | 43,000* | 39,000 |
| No proxy, TLS at the server, new connections | 13,600 | 3,700 | 14,000* | 12,700 | 5,900 | 13,600* |
| Behind nginx, TLS at nginx, new connections | 7,700 | 6,400 | 9,000 | 7,400 | 8,800 | 8,400 |

\* The load generator held these back, since it does its half of every
connection and handshake. It used at least 95% of its CPUs, or at least 85%
while the server had a whole core to spare, so the server could have answered
more. In every row the server, with nginx where there is one, had 5 cores and
the load generator 3.

- **The last row is the one to expect of a server behind a proxy,** with the
  proxy doing the TLS. The highest of the six is 1.4 times the lowest. In the
  first row it is eleven times.

- **They are closer because much of what they measure is nginx.** It used 3.4
  to 4.6 of the 5 cores it shared with the server, most of that on handshakes,
  which cost it about the same whatever is behind it.

- **Behind nginx, Granian and uvicorn answered more than Muru.** They answered
  8,400 to 9,000 requests a second and Muru 7,400 to 7,700, as each request
  costs them less CPU. Muru's edge takes every request from nginx and hands it
  to a worker, which is a second step that they do not have.

- **Muru does not need the proxy, so the row above is the one to expect of
  it.** Its edge does the TLS itself, and it then answered 13,600 requests a
  second under WSGI and 12,700 under ASGI, on the same 5 cores. That is more
  than any of the servers answered behind nginx.

- **Granian can do its own TLS too.** It answered a little more than Muru that
  way. The load generator held back both of its figures, so its lead is larger
  than they show. It used 0.27 ms of CPU for each request where Muru used 0.36
  and 0.38 ms.

- **Even the last two rows have a handler that does nothing.** One that
  takes a few milliseconds limits every server to far fewer requests
  than these.

A handshake for every request is the worst case. A visitor whose
connection carries several requests makes one handshake for all of them,
so a real site falls between the two kinds of row, and nearer the lower
ones the fewer requests each visitor makes.

**A returning visitor's handshake is shorter, if the server allows
it.** A browser keeps a ticket from its last connection to a site and
offers it on the next, and a server that accepts it skips the part of the
handshake that uses the certificate's key. The client in these measurements did
the same. The table gives the share of visits whose connection resumed
an earlier session, at half load:

| Share of visits, half load (higher is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| Sessions resumed, no proxy | 100% | none | 24% | 100% | 5% | 25% |
| Sessions resumed, behind nginx | 100% | 100% | 100% | 100% | 100% | 100% |

A ticket is good only where it can be read. Muru's edge is one process
and nginx's workers share their sessions, so any ticket they issued
works. Each Granian and uvicorn process can read only its own, so with 4
processes a visitor has to reach the same one again. The client offered
the ticket from the visit before, and with Granian one visit in four
reached the same process as the last. With uvicorn that process was
usually still busy with the last visit, so another took the next one and
few resumed. gunicorn's tickets are good for nothing, since it sets TLS up
afresh for each connection.

**With a handler that does some work, TLS is a small part of the response.**
This table is the measurement of [requests of uneven
cost](load-balancing.md#requests-of-uneven-cost), as visits of two requests,
with and without TLS. A visit's first request is timed from before it
connects, so the handshake is in the figures. They are p90, the 90th
percentile of the response time: 9 in 10 requests were answered within it:

| p90, 2 in 100 slow (lower is better) | Muru WSGI | gunicorn | Granian WSGI | Muru ASGI | uvicorn | Granian ASGI |
| --- | --- | --- | --- | --- | --- | --- |
| No proxy, no TLS, 50% load | 1.4 ms | 1.5 ms | 7.4 ms | 1.4 ms | 1.4 ms | 33 ms |
| No proxy, TLS, 50% load | 1.8 ms | 3.1 ms | 8.3 ms | 1.8 ms | 2.1 ms | 40 ms |
| Behind nginx, no TLS, 50% load | 1.4 ms | 3.8 ms | 8.2 ms | 1.5 ms | 3.2 ms | 137 ms |
| Behind nginx, TLS, 50% load | 1.9 ms | 4.2 ms | 46 ms | 1.9 ms | 4.3 ms | 235 ms |
| No proxy, no TLS, 75% load | 6.3 ms | 8.2 ms | 19 ms | 5.5 ms | 8.7 ms | 73 ms |
| No proxy, TLS, 75% load | 3.4 ms | 23 ms | 17 ms | 9.6 ms | 22 ms | 70 ms |
| Behind nginx, no TLS, 75% load | 5.0 ms | 36 ms | 513 ms | 8.2 ms | 42 ms | 497 ms |
| Behind nginx, TLS, 75% load | 6.5 ms | 40 ms | 497 ms | 7.5 ms | 52 ms | 447 ms |

- **At half load, TLS added about 0.4 ms with Muru.** It added 0.7 ms with
  uvicorn and 1.6 ms with gunicorn. That is the whole of what a visitor would
  notice of a handshake here, apart from the time on the network, which this
  machine does not have.

- **At 75% load, it added most where the worker does the TLS in Python's
  process.** gunicorn went from 8.2 to 23 ms and uvicorn from 8.7 to 22. The
  handshakes use CPU time that their workers needed for requests. Muru's edge
  does them in a process of its own. Muru's figure with TLS was lower under
  WSGI and higher under ASGI, and both by no more than one run differs from
  another.

- **Behind nginx, TLS changed little.** nginx does the handshakes, and how
  the requests were shared among the workers decided the rest, as it did
  without TLS.

Leave room for TLS when you size a server: measure its capacity with TLS
on, and with clients that open new connections, as yours do.

### The type of key the certificate has

Every other figure for HTTPS in this section was measured with an ECDSA
P-256 key. Yours may be of another type. The client that requests the
certificate makes the key, and Certbot, which many sites use with Let's
Encrypt, has made P-384 keys unless told otherwise since version 5.11.0 of
December 2026, when it renews a certificate as well.

The type of the key changes the cost of a full handshake more than the choice
between these two servers does. The table gives the CPU for a request of 14
bytes on a connection of its own, nginx's included, for Muru doing its own TLS
and for nginx doing it in front of uvicorn:

| CPU time for a request on its own connection (lower is better) | Muru WSGI, full handshake | Muru WSGI, session resumed | uvicorn behind nginx, full handshake | uvicorn behind nginx, session resumed |
| --- | --- | --- | --- | --- |
| ECDSA P-256 | 0.55 ms | 0.54 ms | 0.64 ms | 0.57 ms |
| ECDSA P-384 | 1.00 ms | 0.53 ms | 0.88 ms | 0.58 ms |
| RSA, 2048 bits | 1.19 ms | 0.53 ms | 1.29 ms | 0.58 ms |

These were taken at 300 requests a second. A server with so little to do uses
more CPU for each request than one at its peak, so compare these figures with
each other and not with those above.

- **A P-384 key made the request cost Muru 1.8 times as much CPU, and nginx
  with uvicorn 1.4 times.** An RSA key cost both about twice as much. Of the
  two, Muru used less CPU with P-256 and RSA keys, and nginx with P-384.

- **A resumed session cost the same whatever the key,** since the key is not
  used. So the type matters most where most visitors are new ones, or where
  the server [seldom resumes a session](#what-tls-adds).

- **With a P-384 or RSA key, expect fewer requests a second than this page
  shows where each comes on a new connection.** Every server's handshakes cost
  more. Over connections kept open the type of key makes next to no
  difference, as there are few handshakes.

The cost is no reason to go back to P-256: Certbot changed its default on
security advice, and a site has to be very busy with new visitors for the
difference to show.

## As each server would be deployed

The tables above put every server through the same arrangements. This one
gives each its own: Muru and Granian do TLS themselves, and gunicorn and
uvicorn have nginx in front of them, on a Unix socket, to do it. The server
and nginx shared 5 cores, and the load generator had 3. The peaks behind nginx
over connections kept open, further up, had 6 and 2, so do not set those
beside these:

```{image} ../images/performance/sites-peak.svg
:alt: Peak requests a second over HTTPS for Muru and Granian on their own and for gunicorn and uvicorn behind nginx, with 1 and 4 workers, for a 14 byte response over connections kept open and over new ones, and for a handler that computes for 5 ms
:width: 100%
```

| 14 byte response over HTTPS, requests a second, peak (higher is better) | Kept open, 1 worker | Kept open, 4 workers | New connections, 1 worker | New connections, 4 workers |
| --- | --- | --- | --- | --- |
| Muru WSGI | 30,300 | 42,500 | 11,000 | 13,500 |
| Granian WSGI | 68,200 | 178,500 | 4,700 | 13,900* |
| gunicorn behind nginx, a connection per request | 4,400 | 13,300 | 3,400 | 6,300 |
| gunicorn behind nginx, connections kept open | 5,800 | 20,100 | 4,600 | 6,400 |
| Muru ASGI | 53,300 | 55,200 | 13,400 | 12,700 |
| Granian ASGI | 68,600 | 136,400 | 4,700 | 13,500* |
| uvicorn behind nginx, a connection per request | 13,000 | 33,600 | 7,900 | 7,500 |
| uvicorn behind nginx, connections kept open | 42,600 | 73,200 | 9,200 | 8,800 |

\* The load generator held this back. It used 5.3 or more of its 6 CPUs, and
the server no more than 3.7 of its 5.

| 14 byte response over HTTPS, 4 workers, peak | CPU time for a request, kept open (lower is better) | CPU time for a request, new connections (lower is better) | Cores used of 5, kept open | Cores used of 5, new connections |
| --- | --- | --- | --- | --- |
| Muru WSGI | 0.10 ms | 0.36 ms | 4.4 | 4.8 |
| Granian WSGI | 0.03 ms | 0.27 ms | 4.9 | 3.7 |
| gunicorn behind nginx, a connection per request | 0.35 ms | 0.77 ms | 4.7 | 4.9 |
| gunicorn behind nginx, connections kept open | 0.24 ms | 0.77 ms | 4.8 | 5.0 |
| Muru ASGI | 0.08 ms | 0.38 ms | 4.6 | 4.8 |
| Granian ASGI | 0.03 ms | 0.27 ms | 4.3 | 3.6 |
| uvicorn behind nginx, a connection per request | 0.14 ms | 0.66 ms | 4.8 | 5.0 |
| uvicorn behind nginx, connections kept open | 0.07 ms | 0.56 ms | 4.9 | 5.0 |

nginx ran 6 worker processes, and they took their share of the 5 cores. So
did Muru's edge, which does the same work. This is how each divided them:

| 14 byte response over HTTPS, 4 workers, peak: cores used of 5 | Kept open, nginx or the edge | Kept open, the server's workers | New connections, nginx or the edge | New connections, the server's workers |
| --- | --- | --- | --- | --- |
| Muru WSGI | 2.2 | 2.2 | 4.0 | 0.8 |
| Granian WSGI | none | 4.9 | none | 3.7 |
| gunicorn behind nginx, a connection per request | 1.1 | 3.6 | 3.4 | 1.5 |
| gunicorn behind nginx, connections kept open | 1.0 | 3.8 | 3.4 | 1.6 |
| Muru ASGI | 2.4 | 2.2 | 3.7 | 1.1 |
| Granian ASGI | none | 4.3 | none | 3.6 |
| uvicorn behind nginx, a connection per request | 2.0 | 2.9 | 4.1 | 0.9 |
| uvicorn behind nginx, connections kept open | 2.6 | 2.3 | 4.4 | 0.6 |

- **Nearly all of these peaks were held back by the 5 cores.** With 4 workers
  Muru used 4.4 to 4.8 of them, gunicorn and uvicorn with nginx 4.7 to 5.0,
  and Granian WSGI over connections kept open 4.9. The exceptions are the
  figures marked above, where the load generator was the limit, and Granian
  ASGI over connections kept open, which used 4.3.

- **On Muru it shows most, since one worker nearly fills the machine.** One
  ASGI worker and the edge used 3.8 cores over connections kept open, so 4
  workers answered hardly more. [The same workers with more
  cores](throughput.md#the-same-workers-with-more-cores) shows what Muru does
  when it has them.

- **With new connections, the figures behind nginx are close because they are
  mostly nginx's.** It used 3.4 to 4.4 of the cores, most of that on
  handshakes, and the server's workers 0.6 to 1.6. A handshake costs nginx
  about the same whatever is behind it. More cores, which were not measured
  here, should raise these figures together until nginx passes on more than
  the server's workers can answer. gunicorn's would get there first, as a
  request costs them 0.24 to 0.25 ms and uvicorn's 0.07 to 0.12 ms.

- **Over connections kept open they are not close,** though the cores were as
  full. There are few handshakes then, and what each server costs shows.

- **nginx's connections to the server decide much of this.** With a pool of
  them uvicorn answered over twice as many small requests as with a
  connection for each. gunicorn answered half as many again.

- **With a connection for each request, uvicorn and nginx together cost more
  CPU than Muru,** 0.14 against 0.08 ms a request, and Muru answered 1.6 times
  as many with 4 workers. With a pool they cost less, 0.07 ms, and answered a
  third more than Muru.

- **With new connections from clients, one worker can be enough to fill the
  machine.** One Muru ASGI worker answered as many as four did, and so did one
  uvicorn worker behind nginx, since the handshakes, in the edge or in nginx,
  had filled the cores. gunicorn needed more workers, as each of its requests
  costs the worker more.

- **One Granian worker did few handshakes,** since unless told otherwise it
  does its networking on one thread. With 4 workers Granian used the least
  CPU for a connection of all of them, 0.27 ms.

With a handler that does some work the arrangement hardly shows:

| Requests a second over HTTPS, new connections, peak (higher is better) | 5 ms of Python, 1 worker | 5 ms of Python, 4 workers | 3 ms of Python in 30 ms, 1 worker | 3 ms of Python in 30 ms, 4 workers |
| --- | --- | --- | --- | --- |
| Muru WSGI | 192 | 771 | 123 | 503 |
| Granian WSGI | 189 | 712 | 130 | 506 |
| gunicorn behind nginx, a connection per request | 183 | 708 | 129 | 400 |
| gunicorn behind nginx, connections kept open | 181 | 709 | 128 | 396 |
| Muru ASGI | 191 | 764 | 309 | 1,252 |
| Granian ASGI | 173 | 752 | 313 | 1,191 |
| uvicorn behind nginx, a connection per request | 191 | 757 | 305 | 1,201 |
| uvicorn behind nginx, connections kept open | 192 | 758 | 309 | 1,198 |

- **At 5 ms of Python, every arrangement answered 173 to 193 requests a second
  for each worker.**

- **For requests that mostly wait, the interface decided it.** A WSGI worker
  here has 4 threads, and an event loop holds as many as it is given. [WSGI
  with requests that wait](wsgi-and-asgi.md#wsgi-with-requests-that-wait)
  explains the difference.

Below the peak, how requests are shared among the workers matters more. The
table is for requests of [uneven
cost](load-balancing.md#requests-of-uneven-cost), as visits of two requests
over HTTPS:

| p90 response time (lower is better) | Half load | Three quarters load |
| --- | --- | --- |
| Muru WSGI | 1.8 ms | 3.4 ms |
| Granian WSGI | 8.3 ms | 17 ms |
| gunicorn behind nginx, a connection per request | 2.0 ms | 9.4 ms |
| gunicorn behind nginx, connections kept open | 4.2 ms | 40 ms |
| Muru ASGI | 1.8 ms | 9.6 ms |
| Granian ASGI | 40 ms | 70 ms |
| uvicorn behind nginx, a connection per request | 1.9 ms | 9.7 ms |
| uvicorn behind nginx, connections kept open | 4.3 ms | 52 ms |

**A pool of connections to gunicorn or uvicorn answers more requests, and
holds fast ones up behind slow ones.** Which is better depends on the
application. If its requests all cost much the same, keep connections open.
If some take far longer than others, compare the two with your own traffic.

## What this means for a comparison

A server measured with nothing in front of it is not the server as it
is deployed behind a proxy. The proxy's cost for each request lowers
the peak of the fastest servers most, and how the proxy reaches the
server changes how a slow request holds up the others, for better or
worse. Handshakes then cost more than the server itself does: [with a new
TLS connection for each request](#what-tls-adds), the fastest server behind
nginx answered 1.4 times what the slowest did, where in the usual benchmark it
answered eleven times as much.

Measure a server in the setup it will be deployed in, with the proxy if it
will have one, with TLS, and with clients that connect as yours do.
