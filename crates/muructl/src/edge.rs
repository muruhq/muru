//! The edge process (design specification sections 2.3 and 4.4): spawned
//! by the daemon from its own executable with the listening socket already
//! bound and handed down, so an edge can be replaced without refusing a
//! connection. The daemon pushes routing snapshots over the edge's control
//! socket; the edge keeps the last good one.

use std::os::fd::{AsRawFd, FromRawFd};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::Context as _;
use clap::{Args, Subcommand};
use muru_proto::edge::v1 as pb;
use muru_proto::edge::v1::edge_control_server::{EdgeControl, EdgeControlServer};
use tonic::{Request, Response, Status};

type RequestBatches = std::pin::Pin<
    Box<dyn futures::Stream<Item = Result<muru_proto::admin::v1::RequestBatch, Status>> + Send>,
>;

/// The edge subcommands.
#[derive(Subcommand)]
pub enum EdgeCommand {
    /// Run an edge process on a listener inherited from the daemon.
    Run(Box<EdgeRunArgs>),
}

/// What the daemon starts an edge with.
#[derive(Args)]
pub struct EdgeRunArgs {
    /// A bound, listening socket as its file descriptor, with :tls when
    /// the edge terminates TLS on it, or :tunnel=NAME when it is the
    /// listener of the tunnel with that name. The first is the main
    /// listener.
    #[arg(long = "listener", value_name = "FD[:tls|:tunnel=NAME]", required = true, value_parser = parse_listener)]
    listeners: Vec<HandedListener>,

    /// The Unix socket to serve the control protocol on.
    #[arg(long, value_name = "PATH")]
    control: PathBuf,

    /// Where the access log goes: a file path, or off.
    #[arg(long, value_name = "PATH", default_value = "off")]
    access_log: String,

    /// The file the edge's standard output and error are, which SIGUSR1
    /// opens again by this path.
    #[arg(long, value_name = "PATH")]
    log: Option<PathBuf>,

    /// A worker socket to serve from the start, before any snapshot.
    #[arg(long = "worker-socket", value_name = "PATH")]
    worker_sockets: Vec<PathBuf>,

    /// Where upload routes store files; the quota comes with each
    /// snapshot, as the other limits do.
    #[arg(long, value_name = "PATH")]
    spool: Option<PathBuf>,

    /// The rate limits' buckets, shared with the node's other edge
    /// processes; this process's own when absent.
    #[arg(long, value_name = "PATH")]
    rate_buckets: Option<PathBuf>,

    /// A Unix socket on which the listener is handed to whoever connects:
    /// a daemon that restarted without it.
    #[arg(long, value_name = "PATH")]
    listener_socket: Option<PathBuf>,

    /// Whose daemon the edge serves, for its process title: user, system,
    /// or the daemon's state directory.
    #[arg(long, value_name = "SCOPE", default_value = "")]
    scope: String,
}

/// A listener as the daemon hands it over: its descriptor, whether it
/// carries TLS, and the tunnel's name when it is a tunnel's.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HandedListener {
    fd: i32,
    tls: bool,
    tunnel: Option<String>,
}

/// Parse FD, FD:tls or FD:tunnel=NAME.
fn parse_listener(text: &str) -> Result<HandedListener, String> {
    let (fd, tls, tunnel) = match text.split_once(':') {
        Some((fd, "tls")) => (fd, true, None),
        Some((fd, kind)) => match kind.strip_prefix("tunnel=") {
            Some(name) if muru_edge::tunnel::names(name) => (fd, false, Some(name.to_owned())),
            _ => return Err(format!("{kind:?} is not tls or tunnel=NAME")),
        },
        None => (text, false, None),
    };

    let fd: i32 = fd
        .parse()
        .map_err(|_| format!("{text:?} is not a file descriptor number"))?;

    Ok(HandedListener { fd, tls, tunnel })
}

/// Run the edge until the daemon tells it to stop or a listener fails.
pub async fn run(args: EdgeRunArgs) -> anyhow::Result<()> {
    // Section 2.1: the edge's process title.

    let tag = std::env::var(muru_controller::instance::TAG_VARIABLE).ok();
    let title = muru_controller::instance::scoped_title("edge", &args.scope, tag.as_deref());
    muru_common::title::set(&title, "muru-edge");

    // The listeners were bound by the daemon and inherited across exec.

    let mut inherited = Vec::new();

    for handed in &args.listeners {
        let fd = handed.fd;

        // SAFETY: the daemon passed this descriptor for the edge to own,
        // and nothing else in this process refers to it.

        let listener = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) };

        // A TCP listener or a Unix socket, told apart by the address the
        // descriptor is bound to (section 4.2).

        let listener = muru_edge::Socket::from(listener);
        listener
            .address()
            .with_context(|| format!("the inherited listener {fd} has no address"))?;
        inherited.push(muru_edge::Inherited {
            listener,
            tls: handed.tls,
            tunnel: handed.tunnel.clone(),
        });
    }

    // The edge is given its listeners and binds none of its own, so the
    // address it would bind is only a placeholder when every listener is
    // a Unix socket.

    let listen = inherited
        .iter()
        .find_map(|inherited| inherited.listener.address().ok()?.tcp())
        .unwrap_or(muru_edge::UNIX_ADDRESS);

    let handing_back = match &args.listener_socket {
        Some(path) => {
            let copies = inherited
                .iter()
                .map(|inherited| inherited.listener.try_clone())
                .collect::<Result<Vec<_>, _>>()?;
            Some(hand_back_listeners(path, copies)?)
        }
        None => None,
    };

    // Section 4.11: without a usable spool, upload routes answer 507.
    // The limits, the spool's quota among them, come with the first
    // snapshot; the defaults serve until then (section 4.6).

    let spool = args.spool.as_ref().and_then(|path| {
        muru_edge::uploads::Spool::new(path.clone(), None)
            .map_err(|error| {
                muru_common::muru_eprintln!(
                    "the upload spool {} is unusable: {error}",
                    path.display()
                );
            })
            .ok()
    });

    // Section 11.2: which records are written comes with the first
    // snapshot, from the daemon's [logs] table; every one until then.

    let access_log = muru_edge::access::Config {
        destination: match args.access_log.as_str() {
            "off" => muru_edge::access::Destination::Off,
            path => muru_edge::access::Destination::File(PathBuf::from(path)),
        },
        ..muru_edge::access::Config::default()
    };

    let resolver = Arc::new(muru_edge::tls::Resolver::default());
    let edge = muru_edge::Edge::adopt(
        muru_edge::Config {
            listen,
            app: String::new(),
            release: String::new(),
            sockets: args.worker_sockets.clone(),
            groups: Vec::new(),
            mounts: Vec::new(),
            static_dirs: Vec::new(),
            requests: Vec::new(),
            rewrite: Vec::new(),
            client_classes: Default::default(),
            asked: muru_edge::RequestLimits::default(),
            max_queued_requests: 0,
            accel_redirect: false,
            cgi_local_redirect: false,
            grpc_web_origins: Vec::new(),
            errors: Arc::new(muru_edge::errors::ErrorPolicy::default()),
            development: false,
            occasions: muru_edge::occasions::Setting::Calendar,
            access_log,
            limits: muru_edge::Limits::default(),
            compression: muru_edge::compression::Compression::default(),
            trust: muru_edge::proxy::Trust::default(),
            https: None,
            spool,
            rate_buckets: args.rate_buckets.clone(),
            recorder: None,
            tunnel: None,
        },
        inherited,
        Arc::clone(&resolver),
    )
    .await?;
    let pools = edge.pools();
    let routed = Arc::clone(&pools);
    let listeners = edge.listeners();
    let connections = edge.connections();
    let limits = edge.limits();
    let (stop_tx, mut stop_rx) = tokio::sync::mpsc::channel::<()>(1);
    let drainer = edge.drainer();

    // The control socket, on which the daemon pushes snapshots.

    let _ = std::fs::remove_file(&args.control);
    let control = tokio::net::UnixListener::bind(&args.control)
        .with_context(|| format!("binding the control socket {}", args.control.display()))?;
    let incoming = muru_controller::listen::surviving(
        tokio_stream::wrappers::UnixListenerStream::new(control),
        "the edge's control socket",
    );
    let service = EdgeControlServer::new(Control {
        pools,
        resolver,
        listeners,
        access_log: edge.access_log(),
        connections,
        limits: limits.clone(),
        version: AtomicU64::new(0),
        stop: stop_tx,
        own_log: args.log.clone(),
        drainer: drainer.clone(),
    });
    let mut api = tokio::spawn(async move {
        tonic::transport::Server::builder()
            .add_service(service)
            .serve_with_incoming(incoming)
            .await
            .map_err(anyhow::Error::from)
    });

    // Section 11.3: SIGUSR1 reopens the access log and the edge's own
    // log by name, after something has renamed them.

    let access_log = edge.access_log();
    let written = edge.access_log();
    let own_log = args.log.clone();
    let mut reopen = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::user_defined1())?;
    tokio::spawn(async move {
        while reopen.recv().await.is_some() {
            let _ = reopen_files(&access_log, own_log.as_deref()).await;
        }
    });

    let mut serving = tokio::spawn(edge.run());
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    muru_common::muru_eprintln!("edge serving {listen} (pid {})", std::process::id());
    let outcome = tokio::select! {
        served = &mut serving => {
            // Section 13.3: the accept loops end when the daemon has the
            // edge drain without stopping it yet; it keeps relaying what
            // its WebSockets carry until the daemon, its workers stopped,
            // tells it to stop.

            let served = served.map_err(anyhow::Error::from).and_then(|result| result);

            if served.is_ok() {
                tokio::select! {
                    _ = stop_rx.recv() => {}
                    _ = terminate.recv() => {}
                }
            }

            served
        }
        served = &mut api => served.map_err(anyhow::Error::from).and_then(|result| result),
        _ = stop_rx.recv() => Ok(()),
        _ = terminate.recv() => Ok(()),
    };

    // Section 13.4: told to stop, the edge stops accepting, lets the
    // requests in flight finish and closes idle connections, then exits.
    // Whatever waits in a listener's backlog is accepted by the daemon's
    // next edge, which holds the same sockets.

    // The grace is the longest request deadline in force, a host's or a
    // route's own included (section 4.6).

    if outcome.is_ok() {
        let grace = routed.current().longest_deadline(&limits.current());
        muru_common::muru_eprintln!("edge draining (pid {})", std::process::id());

        if !drainer.drain(grace).await {
            muru_common::muru_eprintln!(
                "edge exiting with connections still open after {} seconds",
                grace.as_secs()
            );
        }
    }

    // The lines of the last requests are written before the edge exits, unless
    // the destination has stalled.

    let _ = tokio::task::spawn_blocking(move || written.flush(Duration::from_secs(2))).await;
    let _ = std::fs::remove_file(&args.control);

    if let Some(path) = &args.listener_socket {
        let _ = std::fs::remove_file(path);
    }

    drop(handing_back);
    outcome
}

/// Section 11.3: open the access log, with the files virtual hosts name,
/// and the edge's own log again by name, saying so in the edge's log, as
/// SIGUSR1 and the ReopenLogs call ask. Gives what could not be reopened,
/// or nothing.
async fn reopen_files(
    access_log: &Arc<muru_edge::access::AccessLog>,
    own_log: Option<&std::path::Path>,
) -> Option<String> {
    let mut failed = None;

    // The writer thread reopens the file after the lines queued before
    // the request, which this waits for off the runtime.

    let log = Arc::clone(access_log);

    let reopened = match tokio::task::spawn_blocking(move || log.reopen()).await {
        Ok(reopened) => reopened.map_err(|error| error.to_string()),
        Err(error) => Err(error.to_string()),
    };

    match reopened {
        Ok(()) => muru_common::muru_eprintln!("edge reopened the access log"),
        Err(error) => {
            muru_common::muru_eprintln!("edge could not reopen the access log: {error}");
            failed = Some(format!("the access log: {error}"));
        }
    }

    // Its own log is reopened onto its standard streams, after the line
    // above, which goes to the file being replaced.

    if let Some(path) = own_log {
        match muru_controller::logs::reopen_standard_streams(path) {
            Ok(()) => muru_common::muru_eprintln!("edge reopened {}", path.display()),
            Err(error) => {
                muru_common::muru_eprintln!("edge could not reopen {}: {error}", path.display());
                failed = Some(format!("{}: {error}", path.display()));
            }
        }
    }

    failed
}

/// Serve the listener-return socket: each connection receives a copy of
/// every listening socket over SCM_RIGHTS, in order, then the connection
/// closes.
fn hand_back_listeners(
    path: &std::path::Path,
    listeners: Vec<muru_edge::Socket>,
) -> anyhow::Result<std::thread::JoinHandle<()>> {
    let _ = std::fs::remove_file(path);
    let socket = std::os::unix::net::UnixListener::bind(path)
        .with_context(|| format!("binding the listener socket {}", path.display()))?;

    Ok(std::thread::spawn(move || {
        let mut failures = muru_common::accept::Failures::new();

        loop {
            // Issue 1356: a failed accept comes back at once for as long
            // as its cause lasts, so a shortage is waited out.

            let connection = match socket.accept() {
                Ok((connection, _)) => connection,
                Err(error) => {
                    let Some(retry) = failures.failed(&error) else {
                        break;
                    };

                    if let Some(report) = retry.report {
                        tracing::warn!(
                            "a connection to the listener socket could not be accepted: {report}"
                        );
                    }

                    if let Some(pause) = retry.pause {
                        std::thread::sleep(pause);
                    }

                    continue;
                }
            };

            for listener in &listeners {
                if muru_controller::fdpass::send_fd(&connection, listener.as_raw_fd()).is_err() {
                    break;
                }
            }
        }
    }))
}

/// The control service: snapshots in, status out.
struct Control {
    pools: Arc<muru_edge::Pools>,
    resolver: Arc<muru_edge::tls::Resolver>,
    listeners: Vec<(muru_edge::Address, bool)>,
    access_log: Arc<muru_edge::access::AccessLog>,
    connections: muru_edge::ConnectionCounts,
    version: AtomicU64,
    /// Changes the limits a snapshot carries (section 4.6).
    limits: muru_edge::LimitsControl,
    stop: tokio::sync::mpsc::Sender<()>,
    /// The edge's own log, which ReopenLogs opens again with the access
    /// log.
    own_log: Option<PathBuf>,
    /// Section 13.3: closes the connections and stops the accept loops
    /// when the daemon has the edge drain ahead of stopping it.
    drainer: muru_edge::Drainer,
}

#[tonic::async_trait]
impl EdgeControl for Control {
    async fn apply(&self, request: Request<pb::Snapshot>) -> Result<Response<pb::Applied>, Status> {
        let snapshot = request.into_inner();

        // The tables are built and every worker new to the routing
        // connected, the rest keeping their connections (section 5.1),
        // before anything replaces the last good snapshot, and so are the
        // certificates.

        let previous = self.pools.current();
        let routing = muru_edge::routing::Routing::from_snapshot(&snapshot, Some(&*previous))
            .await
            .map_err(|error| Status::failed_precondition(format!("{error:#}")))?;
        let mut certificates = Vec::new();

        for host in &snapshot.hosts {
            if host.certificate_pem.is_empty() {
                continue;
            }

            let (chain, key) = muru_edge::tls::parse_pem(&host.certificate_pem, &host.key_pem)
                .map_err(|error| {
                    Status::failed_precondition(format!("host {}: {error:#}", host.name))
                })?;
            let key = muru_edge::tls::certified_key(chain, key).map_err(|error| {
                Status::failed_precondition(format!("host {}: {error:#}", host.name))
            })?;
            certificates.push(muru_edge::tls::HostCertificate {
                names: host.names.clone(),
                listeners: host.listeners.clone(),
                key,
                default: host.default,
                fallback: false,
            });
        }

        // Section 4.3: a listener's own certificate, for a connection
        // no host with a certificate claims.

        for own in &snapshot.listener_certificates {
            let refused = |error: anyhow::Error| {
                Status::failed_precondition(format!("listener {}: {error:#}", own.listener))
            };
            let (chain, key) =
                muru_edge::tls::parse_pem(&own.certificate_pem, &own.key_pem).map_err(refused)?;

            certificates.push(muru_edge::tls::HostCertificate {
                names: Vec::new(),
                listeners: vec![own.listener.clone()],
                key: muru_edge::tls::certified_key(chain, key).map_err(refused)?,
                default: false,
                fallback: true,
            });
        }

        let certificates = muru_edge::tls::Certificates::new(certificates)
            .map_err(|error| Status::failed_precondition(format!("{error:#}")))?;

        // Section 5.1: a worker that did not answer is left out of its
        // pool and reported to the daemon, rather than refusing the
        // snapshot for every application.

        let unreachable: Vec<pb::UnreachableWorker> = routing
            .unreachable()
            .iter()
            .map(|worker| {
                tracing::warn!(
                    app = %worker.app,
                    release = %worker.release,
                    socket = %worker.socket.display(),
                    reason = %worker.reason,
                    "a worker could not be connected to; the snapshot is applied without it"
                );
                pb::UnreachableWorker {
                    app: worker.app.clone(),
                    release: worker.release.clone(),
                    socket: worker.socket.display().to_string(),
                    reason: worker.reason.clone(),
                }
            })
            .collect();

        // Section 4.6: the limits change with the tables, for the
        // connections accepted from now on.

        if let Some(limits) = &snapshot.limits {
            // Section 4.18: a listener's own are laid over them, by its
            // address.

            let listeners = snapshot
                .listener_limits
                .iter()
                .filter_map(|own| {
                    Some((
                        own.listener.parse().ok()?,
                        muru_edge::ListenerLimits::from_message(own),
                    ))
                })
                .collect();
            self.limits
                .apply(muru_edge::Limits::from_message(limits), &listeners);
        }

        // Section 11.2: so do the access log's filters, for the records
        // completed from now on.

        if let Some(choices) = muru_edge::access::Choices::from_snapshot(&snapshot) {
            self.access_log.set_choices(choices);
        }

        self.resolver.replace(certificates);
        self.pools.apply(routing);
        self.version.store(snapshot.version, Ordering::Relaxed);
        Ok(Response::new(pb::Applied {
            version: snapshot.version,
            unreachable,
        }))
    }

    async fn get_status(
        &self,
        _: Request<pb::EdgeStatusRequest>,
    ) -> Result<Response<pb::EdgeStatus>, Status> {
        Ok(Response::new(pb::EdgeStatus {
            pid: std::process::id(),
            listen: self.listeners[0].0.to_string(),
            snapshot_version: self.version.load(Ordering::Relaxed),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            listeners: self
                .listeners
                .iter()
                .map(|(address, tls)| pb::Listener {
                    address: address.to_string(),
                    tls: *tls,
                })
                .collect(),
        }))
    }

    async fn get_metrics(
        &self,
        _: Request<pb::MetricsRequest>,
    ) -> Result<Response<pb::MetricsReport>, Status> {
        let routing = self.pools.current();
        let samples =
            muru_edge::metrics::edge_samples(&self.access_log, &routing, &self.connections)
                .iter()
                .map(muru_edge::metrics::Sample::to_message)
                .collect();
        Ok(Response::new(pb::MetricsReport { samples }))
    }

    async fn get_recent(
        &self,
        request: Request<pb::RecentRequest>,
    ) -> Result<Response<pb::RecentRequests>, Status> {
        let limit = request.into_inner().limit.max(1) as usize;
        let minute = self.access_log.last_minute();
        let routing = self.pools.current();
        let mut pools = Vec::new();
        let websockets = self.access_log.websocket_counts();

        for app_pools in routing.app_pools() {
            let (app, release) = app_pools.labels();

            for (group, pool) in app_pools.pools() {
                let workers = pool.workers();
                let open = websockets
                    .get(&(app.to_owned(), release.to_owned(), group.clone()))
                    .copied()
                    .unwrap_or(0);
                pools.push(pb::PoolState {
                    app: app.to_owned(),
                    release: release.to_owned(),
                    group,
                    workers: workers.len() as u32,
                    slots: workers.iter().map(|worker| worker.slots as u32).sum(),
                    busy: workers.iter().map(|worker| worker.in_flight as u32).sum(),
                    threads: workers.iter().map(|worker| worker.threads as u32).sum(),
                    threads_busy: workers
                        .iter()
                        .map(|worker| worker.threads_busy as u32)
                        .sum(),
                    loop_slots: workers.iter().map(|worker| worker.loop_slots as u32).sum(),
                    loop_busy: workers.iter().map(|worker| worker.loop_busy as u32).sum(),
                    waiting: pool.waiting() as u32,
                    websockets: open as u32,
                });
            }
        }

        let micros = |took: Option<Duration>| took.map(|took| took.as_micros() as u64);
        let records = self
            .access_log
            .recent(limit)
            .into_iter()
            .map(|record| pb::AccessRecord {
                started_unix_ms: record
                    .started
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |since| since.as_millis() as u64),
                request_id: record.request_id,
                client: record.client.to_string(),
                app: record.app,
                release: record.release,
                host: record.host,
                group: record.group,
                mount: record.mount,
                method: record.method,
                target: record.target,
                status: u32::from(record.status),
                reason: record.reason,
                bytes: record.bytes,
                worker: record.worker.map_or(-1, |worker| worker as i32),
                queue_us: record.queue.as_micros() as u64,
                application_us: record.application.as_micros() as u64,
                total_us: record.total.as_micros() as u64,
                edge_us: micros(record.phases.edge),
                transit_us: micros(record.phases.transit),
                pickup_us: micros(record.phases.pickup),
                gil_us: micros(record.phases.gil),
                prepare_us: micros(record.phases.prepare),
                loop_us: micros(record.phases.event_loop),
                handler_us: micros(record.phases.handler),
                return_us: micros(record.phases.returning),
                body_us: micros(record.phases.body),
                gil_wait_us: micros(record.waits.gil_wait),
                gc_pause_us: micros(record.waits.gc_pause),
                loop_held_us: micros(record.waits.loop_held),
                websocket_close: record
                    .websocket
                    .map(|end| format!("closed by {}, code {}", end.by, end.code))
                    .unwrap_or_default(),
            })
            .collect();
        Ok(Response::new(pb::RecentRequests {
            records,
            minute_requests: minute.requests,
            minute_errors: minute.errors,
            minute_seconds: minute.seconds,
            pools,
        }))
    }

    async fn get_web_sockets(
        &self,
        request: Request<pb::WebSocketsRequest>,
    ) -> Result<Response<pb::WebSockets>, Status> {
        let request = request.into_inner();
        Ok(Response::new(muru_edge::endpoints::report(
            &self.access_log,
            &request.app,
            request.limit as usize,
        )))
    }

    async fn get_requests(
        &self,
        request: Request<pb::RequestsRequest>,
    ) -> Result<Response<pb::Requests>, Status> {
        let request = request.into_inner();
        Ok(Response::new(muru_edge::requests::report(
            &self.access_log,
            &self.pools.current(),
            &request.app,
            request.limit as usize,
        )))
    }

    type WatchRequestsStream = RequestBatches;

    async fn watch_requests(
        &self,
        request: Request<muru_proto::admin::v1::WatchRequestsRequest>,
    ) -> Result<Response<Self::WatchRequestsStream>, Status> {
        use futures::StreamExt as _;

        let watch = muru_edge::finished::Watch::parse(&request.into_inner())
            .map_err(Status::invalid_argument)?;
        let batches = muru_edge::finished::watch(&self.access_log, watch);

        Ok(Response::new(Box::pin(batches.map(Ok))))
    }

    async fn reopen_logs(
        &self,
        _: Request<pb::ReopenLogsRequest>,
    ) -> Result<Response<pb::LogsReopened>, Status> {
        let failed = reopen_files(&self.access_log, self.own_log.as_deref()).await;

        Ok(Response::new(pb::LogsReopened {
            error: failed.unwrap_or_default(),
        }))
    }

    async fn add_preview_tokens(
        &self,
        request: Request<pb::PreviewTokens>,
    ) -> Result<Response<pb::PreviewTokensAdded>, Status> {
        // Section 4.21: the edge keeps a token's hash, never the token.

        for token in request.into_inner().tokens {
            let hash: [u8; 32] = token
                .sha256
                .as_slice()
                .try_into()
                .map_err(|_| Status::invalid_argument("a token's hash is 32 bytes"))?;
            self.pools.previews().add(
                hash,
                &token.app,
                &token.release,
                &token.path,
                Duration::from_millis(token.ttl_ms),
            );
        }

        Ok(Response::new(pb::PreviewTokensAdded {}))
    }

    async fn stop(&self, _: Request<pb::StopRequest>) -> Result<Response<pb::Stopped>, Status> {
        let _ = self.stop.try_send(());
        Ok(Response::new(pb::Stopped {}))
    }

    async fn drain(
        &self,
        request: Request<pb::DrainRequest>,
    ) -> Result<Response<pb::Drained>, Status> {
        let request = request.into_inner();
        let delay = Duration::from_millis(request.delay_ms);
        let grace = Duration::from_millis(request.grace_ms);

        // Section 13.3: for the delay the edge still accepts, with every
        // connection closing after its response; then it stops accepting
        // and waits for the requests in flight.

        if !delay.is_zero() {
            muru_common::muru_eprintln!(
                "edge closing connections after their response for {} (pid {})",
                muru_config::format_duration(delay),
                std::process::id()
            );
            self.drainer.announce();
            tokio::time::sleep(delay).await;
        }

        muru_common::muru_eprintln!("edge draining (pid {})", std::process::id());
        let finished = self.drainer.drain(grace).await;

        if !finished {
            muru_common::muru_eprintln!(
                "edge still has connections open after {}",
                muru_config::format_duration(grace)
            );
        }

        Ok(Response::new(pb::Drained { finished }))
    }

    type WatchWakesStream = tokio_stream::wrappers::ReceiverStream<Result<pb::Wake, Status>>;

    async fn watch_wakes(
        &self,
        _: Request<pb::WatchWakesRequest>,
    ) -> Result<Response<Self::WatchWakesStream>, Status> {
        let mut wakes = muru_edge::wake::wakes().subscribe();
        let (sender, receiver) = tokio::sync::mpsc::channel(64);

        tokio::spawn(async move {
            loop {
                let received = tokio::select! {
                    () = sender.closed() => return,
                    received = wakes.recv() => received,
                };

                let (app, release, group) = match received {
                    Ok(key) => key,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => return,
                };

                let wake = pb::Wake {
                    app,
                    release,
                    group,
                };

                if sender.send(Ok(wake)).await.is_err() {
                    return;
                }
            }
        });

        Ok(Response::new(tokio_stream::wrappers::ReceiverStream::new(
            receiver,
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Section 13.18: a tunnel's listener is handed over with its name.

    #[test]
    fn a_listener_is_handed_over_plain_with_tls_or_as_a_tunnel_s() {
        let handed = |fd, tls, tunnel: Option<&str>| HandedListener {
            fd,
            tls,
            tunnel: tunnel.map(str::to_owned),
        };

        assert_eq!(parse_listener("3"), Ok(handed(3, false, None)));
        assert_eq!(parse_listener("4:tls"), Ok(handed(4, true, None)));
        assert_eq!(
            parse_listener("5:tunnel=office"),
            Ok(handed(5, false, Some("office")))
        );

        for refused in ["x", "3:plain", "3:tunnel=", "3:tunnel=unix:/a", "tls"] {
            assert!(parse_listener(refused).is_err(), "{refused}");
        }
    }
}
