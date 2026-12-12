# Appendix D. Environ keys, scope extensions and environment variables

```{admonition} Design specification
:class: note

This page is part of the Muru design specification and describes intended
design, for contributors. The user documentation is authoritative for released
behaviour. See the [specification index](index.md) for status and how the
specification is maintained.
```

## D.1 WSGI environ

| Key | Value |
| --- | --- |
| REQUEST_METHOD, SCRIPT_NAME, PATH_INFO, QUERY_STRING | from the request; SCRIPT_NAME is the trusted prefix, then the part the route strips (`strip_prefix`, section 4.5), then the mount path, and PATH_INFO the rest of the path. Both are percent-decoded, their bytes as a Latin-1 string (PEP 3333), so together they are the decoded path |
| CONTENT_TYPE, CONTENT_LENGTH | from headers; CONTENT_LENGTH also set for buffered chunked bodies |
| SERVER_NAME, SERVER_PORT, SERVER_PROTOCOL | matched or canonical host name, resolved port, client protocol (HTTP/1.1, HTTP/2, HTTP/3) |
| REMOTE_ADDR, REMOTE_PORT | resolved client; REMOTE_PORT only when known |
| HTTP_* | request headers, after stripping and normalisation |
| HTTPS | on for https |
| REQUEST_ID | the request id, also in the access log |
| wsgi.version, wsgi.url_scheme, wsgi.input, wsgi.errors | as PEP 3333; wsgi.errors writes to the worker's stderr stream |
| wsgi.multithread, wsgi.multiprocess, wsgi.run_once | section 6.5 |
| wsgi.input_terminated | always True |
| wsgi.file_wrapper | the muru._native.FileWrapper class: block iteration, descriptor passing when the wrapper is returned as the iterable (section 6.5) |
| muru.wsgi_to_asgi | the handoff object of section 6.14; its handoff() raises muru.HandoffNotEnabled unless the mount has handoff = 'asgi' |
| muru.asgi_state | the ASGI scope state of a request handed from ASGI to WSGI (section 6.14) |
| muru.request_id, muru.release, muru.group, muru.mount | request and placement |
| muru.proxy_addr | original peer when behind trusted proxies |
| muru.host_captures | named groups from regular expression host names |
| muru.subrequest | redirect, error_page or auth_check on a request the edge made for itself (sections 4.10, 4.12 and 4.16); absent on a client's own |
| muru.rewritten_by | route or project on a client's request a rewrite rule sent to another path (section 4.23); absent otherwise |
| muru.original_method, muru.original_path, muru.original_query, muru.original_host | on a request the edge made or a rewrite rule sent on: the request as the client sent it |
| muru.original_status, muru.error_reason | on an error page request: the error's status, an integer, and its reason |
| muru.upload_precheck | true for upload precheck requests |
| muru.uploads | upload references, read through muru.uploads.files() |
| muru.max_body_size | limit in effect |
| muru.request_deadline | absolute request deadline (Unix time, seconds) |
| muru.tls | dictionary of TLS details, present over HTTPS only: version (TLSv1.3 or TLSv1.2), cipher (the negotiated suite), server_name (the SNI, empty when the client sent none) alpn (the negotiated application protocol, empty when none) and ja4 (the JA4 fingerprint of the ClientHello, section 4.14, empty when it could not be read); client certificate details when configured |
| muru.client_class | client class assigned by the edge (section 4.14) |
| muru.site_mode | site mode such as read-only, usually set by an overlay (sections 4.15 and 9.10) |
| muru.overlays | names of overlays active for this request's route |

## D.2 ASGI scope

Standard ASGI 3.0 keys (type, asgi, http_version, method, scheme, path, raw_path, query_string, root_path, headers, client, server, state), with root_path set to the trusted prefix, then the part the route strips (`strip_prefix`, section 4.5), then the mount path, as SCRIPT_NAME is. path and root_path are percent-decoded and then decoded as UTF-8, a byte sequence that is not UTF-8 becoming U+FFFD, and path begins with root_path. raw_path is the path as the client spelled it, still encoded, with a trusted prefix in front of it in the proxy's spelling, so that it decodes to path; it is not the bytes the edge received when a proxy stripped a prefix (issue 1190). Muru values are under scope['extensions']['muru'] with the same names as the muru.* environ keys, plus asgi_to_wsgi, the handoff object of section 6.14, on http scopes; its handoff() raises muru.HandoffNotEnabled unless the mount has handoff = 'wsgi'. Supported extensions: http.response.pathsend and http.response.zerocopysend (file hints), and tls.

## D.3 Environment variables set by Muru

| Variable | Meaning |
| --- | --- |
| MURU_APP, MURU_RELEASE | application and release, also for a command run with the release (section 9.12); a command muructl runs itself for a project has no MURU_RELEASE |
| MURU_GROUP, MURU_WORKER_ID | worker group, and the worker's index within its group, the same as `muru.context().worker_id` and reused when a worker is replaced, set in each worker after the fork; neither is set in the host or a command (issue 852) |
| MURU_RELEASE_DIR | release source (also the working directory) |
| MURU_COMMAND | the declared command that runs, in a command (section 9.12) |
| MURU_DATA_DIR, MURU_MEDIA_DIR, MURU_UPLOADS_DIR | the application's data directory, shared by every release, and its media part (served by file hints and `media:` static entries) and uploads part (never served, `upload.save()`'s default) (section 13.8, issue 849); unset under muructl serve without a data directory |
| MURU_STATIC_DIR | the release's own directory of built static files, `static:` in static entries (section 13.8, issue 850) |
| MURU_PLACE_NAME | one for each named place of the release (section 4.9, issue 1030), NAME the place's name in upper case: the absolute path of the directory the place is bound to, in the host, its workers, commands and services |
| MURU_LOG_LEVEL, MURU_LOG_FORMAT | Python logging defaults |
| MURU_DEVELOPMENT | 1 in the host, workers and commands of a development run: muructl run without --public, and a detour; never under the daemon or muructl serve (issue 852). `muru.context().development` says the same |
| MURU_TUNNEL_URL | the public address of a development run's tunnel, `https://NAME.trycloudflare.com`, in the host, workers, commands and services of `muructl run --tunnel` (section 13.17, issue 1322); a tunnel that comes back under another name starts a new release with the new value; not set otherwise |
| MURU_HTTP_BIND, MURU_SERVER_INDEX, PORT | for each instance of a managed HTTP server (section 9.9): where it listens, as the upstream names it (`unix:/path` or `127.0.0.1:PORT`), its index from 0, and for a port bind the port |
| MURU_UNDER_INIT | set to 1 by the built-in init of a container's PID 1 for the command it runs (section 6.10), which a daemon takes as the reason to shut down on SIGTERM |

MURU_* variables cannot be overridden by application or release settings. MURU_DATA_DIR, MURU_MEDIA_DIR, MURU_UPLOADS_DIR and MURU_STATIC_DIR are never read by muructl as configuration, and under muructl run and muructl serve, which pass on the environment they were started with, one the process has no place for is removed rather than inherited, as is every MURU_PLACE_* the project has no place for; so are MURU_DEVELOPMENT outside a development run and MURU_WORKER_ID outside a worker. An `env` template (section 8.7.1, issue 1031) may refer to any variable of this table that is set before the process starts as `${env:NAME}`, MURU_PLACE_NAME among them; MURU_WORKER_ID, MURU_COMMAND and the variables of one instance of a service or a managed server are set later, for the one process, and a reference to one is refused as unset.

The interface, process count and thread count are not variables (issue 852). Interface is a mount's, a release can mix WSGI and ASGI, and with a factory it is settled in each worker; the process count changes while workers run, by the autoscaler or a scale, so a value fixed at the fork goes stale; and threads are not one number, since mounts and groups have pools of their own. `muru.context()` gives the default mount's interface and the process model. The run directory is not given to the application either: under the daemon it is shared by every application and holds the admin and worker sockets, and muructl reads MURU_RUN_DIR only as a location (D.4).

## D.4 Environment variables read by muructl

| Variable | Meaning |
| --- | --- |
| MURU_DAEMON_CONFIG | the daemon's configuration file (section 13.8); its earlier name, MURU_CONFIG, is refused |
| MURU_SOCKET, MURU_SERVER | admin endpoint for client commands |
| MURU_UV | path to uv; a relative path is taken from the directory the command runs in, and a name with no directory in it is looked up on PATH |
| MURU_LOG | muructl's own log filter (tracing syntax); `info,rmcp=warn` when unset |
| MURU_NO_INIT | set to 1, muructl as a container's PID 1 runs the command itself instead of forking the built-in init (section 6.10), for images that bring tini or use `docker run --init` |
| NO_COLOR | disable coloured output |
| MURU_STATE_DIR, MURU_RUN_DIR, MURU_LOG_DIR, MURU_CACHE_DIR | override file locations (section 13.8); MURU_STATE_DIR is also the user state location a development run keeps its places under. A relative value, of these and of MURU_DAEMON_CONFIG, is taken from the directory the command runs in, and muructl sets it back as the absolute path as it starts, so the processes it starts see that path |
| MURU_SERVE_CONFIG, MURU_SERVE_* | the operator's serve file, which muructl serve, and a command run for the project that takes serve's way, read over the project's and over muru.serve.toml in the project directory settings (section 13.9, ADR 0108), and one variable per setting of serve's, the flag's name in upper snake case (sections 13.9 and 9.12); a command run for the project on its own reads the places and clean environment settings among them, with the serve table's, only when it takes serve's way (section 13.8, issue 1105). MURU_SERVE_PLACE_NAME binds the named place NAME (section 13.8), and MURU_SERVE_VAR_NAME sets the var NAME (sections 8.7.3 and 13.8), its value read as a declared var's is. MURU_SERVE_METADATA_COMMIT is the commit the image was built from, which `${app:revision}` stands for in the project's templates (section 8.7.5), under `--metadata commit=COMMIT`. MURU_SERVE_CLEAN_ENV, true or false, starts the application's processes from a clean environment, and MURU_SERVE_PASS_ENV, names and `PREFIX*` patterns separated by commas, says what is let through to it (section 8.7.4) |
| MURU_COMMAND_AS | `run` or `serve`: the way a project's command run on its own takes, its places and clean environment settings `muructl run`'s or `muructl serve`'s, over what the environment's build record chooses, and under `--as` (sections 9.12 and 13.8, issue 1105) |
| STATE_DIRECTORY, RUNTIME_DIRECTORY, LOGS_DIRECTORY, CACHE_DIRECTORY, CONFIGURATION_DIRECTORY | set by systemd from the unit's directory settings and used when present |
| XDG_CONFIG_HOME, XDG_STATE_HOME, XDG_RUNTIME_DIR, XDG_CACHE_HOME | user-mode defaults on Linux |
