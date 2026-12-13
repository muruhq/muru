# A public address for a development run

`muructl run --tunnel` gives a development run a public HTTPS address,
so that a phone, a colleague or a webhook from another service reaches
the code you are editing. The address comes from a
[Cloudflare quick tunnel](https://developers.cloudflare.com/cloudflare-one/connections/connect-networks/do-more-with-tunnels/trycloudflare/):
Muru starts `cloudflared`, which connects out to Cloudflare, so no port
is opened on your machine or your router and no account is needed.

The run still serves only loopback addresses. The tunnel reaches it on
a loopback listener of its own, and a visitor needs an entry link from
you before the tunnel serves them anything.

## Starting a tunnel

Install `cloudflared` so that it is on your `PATH`, then add the flag:

```console
$ muructl run --tunnel
muru: starting the tunnel
muru: serving shop.wsgi:application on http://127.0.0.1:8080 with 1 worker of 4 threads
muru: tunnel https://calm-river-example.trycloudflare.com (cloudflared quick tunnel, open to link holders)
muru: tunnel entry link, one use, valid 10m: https://calm-river-example.trycloudflare.com/_muru/tunnel/enter?token=6f1d...
muru: more entry links: muructl preview --print
muru: a new tunnel's address can take up to a minute to answer: asked for sooner, its name may be reported as not existing
```

The tunnel starts before the application, which takes a few seconds.

The address is printed as soon as `cloudflared` reports the tunnel
connected, and Cloudflare takes longer to serve a new name everywhere:
for up to a minute a browser may be told that the name does not exist,
or get an error page from Cloudflare numbered 530 or 1016. A browser or
a machine that asked too soon can go on saying the name does not exist
for about a minute. Give a new address a moment before you open it or
pass it on.

When `cloudflared` is not installed the run stops at once and says so.
When the tunnel is not up within 30 seconds, or `cloudflared` exits
first, the run stops with the last lines `cloudflared` wrote, which say
why. Cloudflare limits how many quick tunnels one address makes in a
short time, and refuses the next with `quick tunnel provisioning failed
with status 429`. The run says so in plain words after the lines. Wait a
few minutes and start the run again.

Only the flag starts a tunnel. No setting in a project's files does.

## Letting someone in

The address alone serves nothing of your application. A request through
the tunnel without the gate's cookie gets a `403` page from Muru, and
that includes the [toolbar](toolbar.md)'s pages.

An entry link lets one browser in. Opening it sets a cookie for the
tunnel's address and sends the browser to the site's front page; from
then on that browser is served like any other. Each link works once.
The link printed when the tunnel comes up can be used for 10 minutes.

`muructl preview`, run from the project directory, gives another link:

```console
$ muructl preview --print
https://calm-river-example.trycloudflare.com/_muru/tunnel/enter?token=93ab...
```

- `--valid-for 30m` sets how long the link can be used for. It is one
  minute without the option and at most one hour.

- `--qr` prints the link as a QR code as well, for a phone to scan.

- `--json` prints the answer as JSON.

Against a development run the command always prints the link and never
opens a browser.

A visitor who is done opens `/_muru/tunnel/leave` at the tunnel's
address, which removes the cookie from their browser. Every cookie
stops working when the run ends.

The cookie is named `muru_tunnel`. Muru removes it from the request
before your application sees it.

## Webhooks and other callers without a browser

A service that calls your application cannot open an entry link. Name
the paths it calls in the project's `[tool.muru.run.tunnel]` table, or
`[run.tunnel]` in a `muru.toml` or `muru.local.toml`, and the tunnel
serves them to anyone:

```toml
[tool.muru.run.tunnel]
open_paths = ["/webhooks/stripe", "/api/callback"]
```

Each entry covers its own path and the paths under it: `/webhooks`
covers `/webhooks` and `/webhooks/stripe` and not `/webhooksx`. An
entry that ends with a slash, such as `/webhooks/`, covers the paths
under it and not `/webhooks` itself.

To serve every path to anyone who has the address, set `access`:

```toml
[tool.muru.run.tunnel]
access = "open"
```

Anyone who reaches the application through the tunnel sees a
development run, whose error pages show tracebacks. The dashboard is
not served through the tunnel.

## The toolbar through the tunnel

With `--toolbar`, a browser that entered by an entry link gets the
[toolbar](toolbar.md) on the pages it loads through the tunnel, with
the run's request records, as a browser on `localhost` does.

No one else does. A visitor to one of the `open_paths` who has not
entered gets the page without the toolbar, and the toolbar's own paths
under `/_muru/toolbar/` answer `403`.

Under `access = "open"` the same holds. Anyone with the address is
served the application, without the toolbar. With `--toolbar` the run
still prints an entry link, and `muructl preview --print` gives more,
and a browser that enters by one gets the toolbar:

```console
muru: tunnel https://calm-river-example.trycloudflare.com (cloudflared quick tunnel, open to anyone who has the address)
muru: tunnel entry link for the toolbar, one use, valid 10m: https://calm-river-example.trycloudflare.com/_muru/tunnel/enter?token=6f1d...
muru: more entry links: muructl preview --print
```

Without the toolbar an open tunnel has no entry links, as there is
nothing for one to give.

| Key | Default | Meaning |
| --- | --- | --- |
| `access` | `"link"` | `link` serves those who entered by an entry link; `open` serves anyone |
| `open_paths` | none | path prefixes served to anyone |
| `command` | `"cloudflared"` | the program to run: a name on `PATH`, or a path, a relative one taken from the project |
| `args` | none | further flags for `cloudflared`, after Muru's own, other than those Muru sets |

The lists of `open_paths` and `args` in `muru.local.toml` add to the
project's.

## Further flags for cloudflared

`args` passes flags to `cloudflared` for its connection to Cloudflare,
such as `--protocol http2` on a network that blocks UDP:

```toml
[tool.muru.run.tunnel]
args = ["--protocol", "http2", "--edge-ip-version", "4"]
```

`--region`, `--edge-bind-address` and `--loglevel` are others.

Muru starts `cloudflared` with `--no-autoupdate`, `--metrics`,
`--grace-period`, `--config` and `--url`, and `args` cannot set them.
Nor can it set a flag that sends the tunnel elsewhere or makes it
another tunnel:

| Flag | What it is |
| --- | --- |
| `--url`, `--unix-socket`, `--hello-world`, `--bastion` | where the tunnel sends requests |
| `--config` | the configuration file of `cloudflared` |
| `--metrics` | the address Muru asks whether the tunnel is up |
| `--grace-period` | how long requests in flight get when the run stops |
| `--no-autoupdate` | `cloudflared` does not replace itself while the run supervises it |
| `--name`, `-n`, `--token`, `--token-file`, `--credentials-file`, `--cred-file`, `--credentials-contents` | which tunnel `cloudflared` runs |

Each is refused however it is written, as `--url`, `-url`,
`--url=VALUE` or `-url=VALUE`, and the run stops when it reads the
settings:

```console
$ muructl run --tunnel
muru: error: /home/you/shop/muru.toml: [run] tunnel: args: "--url" sets --url, which is Muru's to set
```

Every entry of `args` is a flag or the value of the flag before it. A
word that is neither, such as `run`, is refused. A value that is also
the name of a command of `cloudflared tunnel`, such as `info`, is
joined to its flag: `--loglevel=info`.

The tunnel takes none of these from anywhere else. `cloudflared` is
started with an empty configuration file, so a `config.yml` in
`~/.cloudflared` or `/etc/cloudflared` is not read, and without the
environment variables that stand for the flags in the table:
`TUNNEL_URL`, `TUNNEL_UNIX_SOCKET`, `TUNNEL_HELLO_WORLD`,
`TUNNEL_BASTION`, `TUNNEL_METRICS`, `TUNNEL_GRACE_PERIOD`,
`NO_AUTOUPDATE`, `TUNNEL_NAME`, `TUNNEL_TOKEN`, `TUNNEL_TOKEN_FILE`,
`TUNNEL_CRED_FILE` and `TUNNEL_CRED_CONTENTS`. Other variables that
`cloudflared` reads, such as `TUNNEL_LOGLEVEL`, reach it from the
run's environment.

## The address in your application

The tunnel's name is new each time it starts. The application, the
project's commands and its services get the address in the environment:

```text
MURU_TUNNEL_URL=https://calm-river-example.trycloudflare.com
```

A request through the tunnel arrives with the public name as its
`Host`, `https` as its scheme and the visitor's own address as the
client's, as Cloudflare reports them.

Django checks the host and, for a form posted over HTTPS, the origin.
Either read the variable or allow every quick tunnel name:

```python
ALLOWED_HOSTS = [".trycloudflare.com", "localhost"]
CSRF_TRUSTED_ORIGINS = ["https://*.trycloudflare.com"]
```

## When the tunnel goes away

Once the tunnel has been up, losing it never stops the run, which keeps
serving on `localhost`. Muru starts `cloudflared` again, and the new
tunnel has a new name. The run prints the new address and a new entry
link and reloads the application, so that `MURU_TUNNEL_URL` holds the
new address. Cookies from the old address do not carry over, so
visitors need a new link.

## Seeing what came through

- `muructl status` shows the tunnel's address and state, and
  `muructl status --json` has them under `tunnel`. Neither shows an
  entry link.

- The access log marks a request that came through the tunnel with
  `tunnel=` and the visitor's address. Its JSON line has `"listener":
  "tunnel"`.

- The dashboard's header shows the tunnel's address, and its list of
  recent requests marks those that came through the tunnel.

- The [metrics](metrics.md) count the tunnel's requests in
  `muru_tunnel_requests_total`, with the application and the listener
  `tunnel` as labels, and the gate's own answers in
  `muru_tunnel_gate_total`.

- `muructl events` shows `tunnel.up` each time the tunnel comes up and
  `tunnel.down` when it is lost.

The gate's own answers carry a reason in the access log:

| Reason | Status | Meaning |
| --- | --- | --- |
| `tunnel_private` | 403 | a request without the gate's cookie |
| `tunnel_entered` | 303 | an entry link was used |
| `tunnel_link_invalid` | 403 | an entry link that is unknown, used already or expired |
| `tunnel_left` | 200 | the cookie was removed at `/_muru/tunnel/leave` |
| `tunnel_no_page` | 404 or 405 | another path under `/_muru/tunnel/`, or a method other than `GET` or `HEAD` |

The token in an entry link is never written to the access log.

## Limits of a quick tunnel

A quick tunnel is for trying things out, and Cloudflare sets its limits:

- It has no uptime guarantee.

- Its name is new each time it starts.

- Cloudflare limits how many quick tunnels one address makes in a short
  time. A run started soon after several others can be refused a tunnel
  for a few minutes.

- Cloudflare limits what passes through it: how many requests are in
  flight at once, the size of a request body, how long a response may
  take, and the kinds of request and response it carries. The limits
  are Cloudflare's and change with it, so consult
  [Cloudflare's documentation of quick tunnels](https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/do-more-with-tunnels/trycloudflare/)
  for what they are.

`--tunnel` is a flag of `muructl run` alone. With `--public` as well,
the run serves the local network directly and the tunnel beside it.

The daemon and `muructl serve` take a tunnel with an account and
hostnames of your own, in
[a named Cloudflare Tunnel](named-tunnel.md).
