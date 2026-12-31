//! The `muructl` binary: CLI, subcommand dispatch and development mode.
//!
//! `muructl run` starts a Python host that preloads one WSGI application
//! and forks workers, then serves HTTP in front of them (design
//! specification sections 6.1 and 13.1). With --reload, a changed source
//! file starts a new release behind the same edge (section 9.8). Every
//! command is defined once with clap, which later generates help, man
//! pages and the CLI reference (section 14.4 and Appendix A).

mod admin;
mod browser;
mod clean_env;
mod completion;
mod daemon_config;
mod daemon_reset;
mod dashboard;
mod detour;
mod devcert;
mod diagnostics;
mod doctor;
mod edge;
mod external;
mod imports;
mod init;
mod instances;
mod log_format;
mod mcp;
mod open;
mod places;
mod preview;
mod print_config;
mod processes;
mod project;
mod project_commands;
mod proto;
mod provision;
mod pstats;
mod release_metadata;
mod render;
mod run_admin;
mod run_filters;
mod run_services;
mod run_tunnel;
mod secret_bindings;
mod serve;
mod serve_admin;
mod serve_limits;
mod serve_scaling;
mod serve_tunnel;
mod service;
mod skill;
mod source;
mod statics;
mod watch;

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use anyhow::Context;
use clap::{Args, CommandFactory as _, FromArgMatches as _, Parser, Subcommand};
use tokio::sync::mpsc;
use tracing_subscriber::Layer as _;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;

use crate::watch::Watch;
use muru_common::filters::{Listed, PathOf, Reach};
use muru_controller::host::{HostProcess, HostSpec};
use muru_controller::logs::Logs;

use crate::run_admin::{HostLink, RunState, SharedHostLink};

/// How often the watcher looks for changes.
const WATCH_INTERVAL: Duration = Duration::from_millis(500);
/// What --reload watches by default; --reload-include adds to it.
const RELOAD_INCLUDE: &str = "**/*.py";
/// How long changes must have stopped before a reload starts.
const DEBOUNCE: Duration = Duration::from_millis(300);

/// Routing edge, control plane and Python runtime for WSGI and ASGI applications.
#[derive(Parser)]
#[command(name = "muructl", version, about, long_about = None)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run an application with an embedded controller and edge (development mode).
    Run(Box<RunArgs>),

    /// A development run behind a local daemon's edge, as a release of an application, for as long as it runs.
    Detour {
        #[command(subcommand)]
        command: detour::DetourCommand,
    },

    /// Run one application in a container: configured from the image and the environment, probes and metrics on an admin port, logs on standard output.
    #[command(
        after_help = "Every setting can also come from the project's [tool.muru.serve] table, \
                      muru.serve.toml in the project directory, the file --config or \
                      MURU_SERVE_CONFIG names, or an environment variable named \
                      MURU_SERVE_ and the flag in upper snake case, such as MURU_SERVE_PROCESSES. \
                      Each file is read over the one before it, a variable wins over the \
                      files and a flag over the variable, and --print-config shows where each \
                      came from. --python, --run-dir and --runtime-dir have the variable and no \
                      key in a table."
    )]
    Serve(Box<serve::ServeArgs>),

    /// Ask a muructl serve in this container whether it is live, ready or started, exiting 0 for yes.
    Probe(serve::ProbeArgs),

    /// Build a project's environment from uv.lock and provide the runtime library, then exit.
    Build(Box<provision::BuildArgs>),

    /// Load an application in a throwaway host and report what would fail, without serving.
    Check(Box<CheckArgs>),

    /// Print the script a shell reads to complete muructl's commands with the tab key.
    Completion(completion::CompletionArgs),

    /// A project's settings as Muru reads them, with no daemon.
    Project {
        #[command(subcommand)]
        command: project::ProjectCommand,
    },

    /// The files of a project's source, the archive of them a daemon is sent, and the sources a daemon holds.
    Source {
        #[command(subcommand)]
        command: source::SourceCommand,
    },

    /// Run a one-off command with a release's interpreter, environment, user and source directory.
    Exec(admin::RunExecArgs),

    /// List or run the commands an application declares.
    #[command(name = "command")]
    Commands {
        #[command(subcommand)]
        command: admin::CommandCommand,
    },

    /// Run or control the daemon.
    Daemon {
        #[command(subcommand)]
        command: admin::DaemonCommand,
    },

    /// Make sure a daemon is running for this user.
    Up(admin::DaemonRunArgs),

    /// Create a release from a source directory and move traffic to it.
    Deploy(Box<admin::DeployArgs>),

    /// Write the release a command line describes as a file to apply, without a daemon.
    Render(Box<render::RenderArgs>),

    /// Manage applications.
    App {
        #[command(subcommand)]
        command: admin::AppCommand,
    },

    /// An application's data directory, shared by its releases: where
    /// each part is and what may be wrong with it.
    Data {
        #[command(subcommand)]
        command: admin::DataCommand,
    },

    /// Manage releases.
    Release {
        #[command(subcommand)]
        command: admin::ReleaseCommand,
    },

    /// Manage virtual hosts.
    Host {
        #[command(subcommand)]
        command: admin::HostCommand,
    },

    /// Manage routes.
    Route {
        #[command(subcommand)]
        command: admin::RouteCommand,
    },

    /// Manage HTTP upstreams.
    Upstream {
        #[command(subcommand)]
        command: admin::UpstreamCommand,
    },
    /// Manage services: commands the daemon keeps running.
    Service {
        #[command(subcommand)]
        command: service::ServiceCommand,
    },

    /// Manage the agents of the daemon's tunnel listeners.
    Tunnel {
        #[command(subcommand)]
        command: admin::TunnelCommand,
    },

    /// Restore traffic to an application's previous release.
    Rollback {
        /// The application.
        app: String,

        #[command(flatten)]
        socket: admin::SocketArgs,

        #[command(flatten)]
        output: admin::JsonArgs,
    },

    /// Take a release out of traffic and stop it.
    Drain {
        /// The release, as app@release.
        release: String,

        #[command(flatten)]
        socket: admin::SocketArgs,

        #[command(flatten)]
        output: admin::JsonArgs,
    },

    /// Run and control rollouts: canaries with gates, and blue/green.
    Rollout {
        #[command(subcommand)]
        command: admin::RolloutCommand,
    },

    /// Pin a worker group's count, or show the autoscaler's state.
    Scale(admin::ScaleArgs),

    /// Replace a worker of a release with a fresh one, gracefully or at
    /// once with --force; or every worker in turn with --all.
    Restart(admin::RestartArgs),

    /// Overlays: list them, activate or end one by hand, preview what
    /// one changes, or make one's changes permanent.
    Overlay {
        #[command(subcommand)]
        command: admin::OverlayCommand,
    },

    /// Named conditions over Muru's own signals: each one's state, or
    /// one's terms and their figures now.
    Condition {
        #[command(subcommand)]
        command: admin::ConditionCommand,
    },

    /// Serve an application's maintenance page at the edge, or serve it
    /// as usual again.
    Maintenance {
        #[command(subcommand)]
        command: admin::MaintenanceCommand,
    },

    /// The daemon's dashboard.
    Dashboard {
        #[command(subcommand)]
        command: admin::DashboardCommand,
    },

    /// Show the status of the daemon or the development run, with an
    /// application's data directory when --app names one, and a run's
    /// own.
    Status {
        /// Add what each part of the data directory holds, which walks it.
        #[arg(long)]
        sizes: bool,

        #[command(flatten)]
        socket: admin::SocketArgs,

        #[command(flatten)]
        processes: processes::ProcessArgs,

        #[command(flatten)]
        output: admin::JsonArgs,
    },

    /// Apply files that say what the daemon serves: applications, their
    /// releases, hosts, routes, upstreams and overlays. It never changes
    /// the daemon's own settings.
    Apply(Box<admin::ApplyArgs>),

    /// What the daemon serves, as applied files state it: export it,
    /// show it or compare files with it.
    Deployment {
        #[command(subcommand)]
        command: admin::DeploymentCommand,
    },

    /// Manage the file secret stores.
    Secret {
        #[command(subcommand)]
        command: admin::SecretCommand,
    },

    /// Manage the certificate store: list what is served and when it
    /// expires, and create, add and remove certificates named certs:NAME.
    Cert {
        #[command(subcommand)]
        command: admin::CertCommand,
    },

    /// Open the project's application, an application on a daemon, or an
    /// instance's dashboard in the browser on this machine.
    Open(Box<open::OpenArgs>),

    /// Preview a release before it takes traffic: open a one-time entry
    /// link to it in the browser, print the link, or print the
    /// Muru-Preview header that reaches it.
    Preview(Box<preview::PreviewArgs>),

    /// Look into a release's workers (status, stacks, tasks, inspect),
    /// and collect diagnostics: a report for a bug report, a bundle of
    /// the system for triage.
    Debug {
        #[command(subcommand)]
        command: admin::DebugCommand,
    },

    /// Check Muru itself: list every socket and file of an installation
    /// with what it is for, who owns it and its condition, and check one
    /// part against another. Reads and never changes anything, works with
    /// no daemon running, and exits 1 when a check fails.
    Doctor(Box<doctor::DoctorArgs>),

    /// The Muru instances on this machine: daemons, development runs and
    /// serves, and what they left behind.
    Instance {
        #[command(subcommand)]
        command: instances::InstanceCommand,
    },

    /// The runtime library on its own: unpack it for an image.
    Cache {
        #[command(subcommand)]
        command: admin::CacheCommand,
    },

    Runtime {
        #[command(subcommand)]
        command: provision::RuntimeCommand,
    },

    /// Change logger levels in a release's workers for a period.
    Logging {
        #[command(subcommand)]
        command: admin::LoggingCommand,
    },

    /// Show or follow the daemon's events.
    Events {
        /// Keep printing events as they happen, after the newest or
        /// every one after --after.
        #[arg(long, short)]
        follow: bool,

        /// List forward from after this sequence number, the oldest kept
        /// with 0, instead of the newest events. A warning says which
        /// of the events after it are no longer kept.
        #[arg(long)]
        after: Option<u64>,

        /// How many events to show: the newest, or with --after the
        /// first after it. Followed with --after, every event after it
        /// is shown.
        #[arg(
            long,
            short = 'n',
            default_value = "200",
            value_name = "COUNT",
            value_parser = clap::value_parser!(u32).range(1..)
        )]
        lines: u32,

        /// Only events whose type matches this pattern, such as
        /// worker.*, where * stands for any run of characters and ? for
        /// one; may be given more than once.
        #[arg(long = "type", value_name = "PATTERN")]
        types: Vec<String>,

        /// Only events about this application or a release of it, or
        /// with app@release about that release.
        #[arg(long, value_name = "APP[@RELEASE]")]
        app: Option<String>,

        /// Only events of this level or a more serious one.
        #[arg(long, value_name = "LEVEL", value_parser = muru_controller::events::LEVELS)]
        level: Option<String>,

        /// Only events no older than this, such as 30m or 2d.
        #[arg(long, value_name = "DURATION", value_parser = muru_config::parse_duration)]
        since: Option<Duration>,

        #[command(flatten)]
        socket: admin::SocketArgs,

        #[command(flatten)]
        output: admin::JsonArgs,
    },

    /// Show or follow a release's output or the access log, list what
    /// the log files take, or reopen them after an external rotation.
    Logs(admin::LogsArgs),

    /// Print the node's metrics as Prometheus text.
    Metrics {
        #[command(flatten)]
        socket: admin::SocketArgs,

        #[command(flatten)]
        output: admin::JsonArgs,
    },

    /// Show the WebSockets open now: how many by endpoint, or each one
    /// with --list.
    Websockets(admin::WebSocketsArgs),
    /// Show the requests in flight now: how many by worker group, queued
    /// or running, or each one
    Requests(admin::RequestsArgs),

    /// Show the request filters that are defined, which the access log's
    /// lists and muructl requests --follow choose requests by: what each
    /// matches, where it is defined and what names it.
    Filters(admin::FiltersArgs),

    /// Serve muructl's operations to a coding agent over the Model Context
    /// Protocol, and keep the skill a project carries for the agent.
    Mcp {
        #[command(subcommand)]
        command: mcp::McpCommand,
    },

    /// The admin API's .proto files this muructl was built from, for a
    /// client that generates its own stubs: write them out, check a copy,
    /// print or list them.
    Proto {
        #[command(subcommand)]
        command: proto::ProtoCommand,
    },

    /// Serve a directory of files with no configuration,
    /// for a built front end or a documentation build.
    ServeStatic(Box<ServeStaticArgs>),

    /// Run an edge process (internal, started by the daemon).
    Edge {
        #[command(subcommand)]
        command: edge::EdgeCommand,
    },

    /// Run a release's log relay (internal, started beside each host).
    Relay {
        #[command(subcommand)]
        command: RelayCommand,
    },
}

/// The relay subcommands.
#[derive(Subcommand)]
enum RelayCommand {
    /// Relay a host's and its workers' output to a release log or to standard error.
    Run(RelayRunArgs),
}

/// What a relay is started with.
#[derive(Args)]
struct RelayRunArgs {
    /// The Unix socket the host listens on for its relay, unless it serves in its own process.
    #[arg(long, value_name = "PATH")]
    connect: Option<PathBuf>,

    /// The Unix socket to serve the relay's reports on.
    #[arg(long, value_name = "PATH")]
    control: PathBuf,

    /// The inherited read end of the host's own output.
    #[arg(long, value_name = "FD")]
    host_output_fd: Option<i32>,

    /// The release log to write, reopened by name on SIGUSR1; standard error without it.
    #[arg(long, value_name = "PATH")]
    log_file: Option<PathBuf>,

    /// A second file every line is written to as well, reopened with the first.
    #[arg(long, value_name = "PATH", requires = "log_file")]
    also_log_file: Option<PathBuf>,

    /// Each worker's queue, in bytes.
    #[arg(long, value_name = "BYTES", default_value_t = muru_controller::relay::DEFAULT_QUEUE)]
    queue: usize,

    /// What a full queue does: drop_oldest or block.
    #[arg(long, value_name = "WHAT", default_value = "drop_oldest", value_parser = muru_controller::relay::Overflow::parse)]
    on_overflow: muru_controller::relay::Overflow,

    /// The release, as app@release, for the process title.
    #[arg(long, value_name = "APP@RELEASE")]
    release: Option<String>,

    /// Where to record the process the relay starts, in place of connecting to a host.
    #[arg(long, value_name = "PATH", requires = "program")]
    record: Option<PathBuf>,

    /// What each line of the process's standard error starts with.
    #[arg(long, value_name = "TEXT", default_value = "")]
    tag: String,

    /// What each line of the process's standard output starts with.
    #[arg(long, value_name = "TEXT", default_value = "")]
    stdout_tag: String,

    /// What the relay's own lines call the process.
    #[arg(long, value_name = "WORDS", default_value = "the process")]
    name: String,

    /// The signal SIGTERM to the relay sends the process, by number.
    #[arg(long, value_name = "NUMBER", default_value_t = libc::SIGTERM)]
    stop_signal: i32,

    /// Send the stop signal to the process's whole group, rather than to
    /// the process and, once it has gone, to what is left of its group.
    #[arg(long)]
    stop_group: bool,

    /// The program for the relay to start and carry the output of, and its arguments.
    #[arg(last = true, value_name = "PROGRAM")]
    program: Vec<String>,
}

/// What `serve-static` takes.
#[derive(Args)]
struct ServeStaticArgs {
    /// The directory to serve.
    directory: PathBuf,

    /// Address to listen on, as IP or IP:PORT.
    #[arg(long, default_value = "127.0.0.1", value_parser = parse_bind)]
    bind: Bind,

    /// Port for HTTP (default 8080), or auto to pick a free port and
    /// print it.
    #[arg(long, value_parser = parse_port)]
    port: Option<Port>,

    /// A file served for a directory, tried in order (default index.html).
    /// Repeatable.
    #[arg(long = "index", value_name = "NAME")]
    index: Vec<String>,

    /// The file served for any path that has no file of its own, for a
    /// single-page application.
    #[arg(long, value_name = "NAME")]
    fallback: Option<String>,

    /// Do not compress responses or serve precompressed variants.
    #[arg(long)]
    no_compression: bool,

    /// Which requests the access log writes, as a list of request
    /// filters separated by commas: errors, http-errors,
    /// http-errors:STATUS (4xx, 5xx or one such as 404),
    /// websocket-errors, slow (a second or more), slow:DURATION or
    /// path:PATTERN, or all (the default) or none alone.
    #[arg(
        long,
        value_name = "FILTERS",
        value_delimiter = ',',
        default_value = "all"
    )]
    access_log: Vec<String>,

    /// Write the access log to this file, as JSON lines, in place of the
    /// terminal; a relative path is taken from the directory the command
    /// runs in.
    #[arg(long, value_name = "PATH")]
    access_log_file: Option<PathBuf>,
}

/// Serve a directory with the edge's static file code and nothing else.
async fn serve_static(args: ServeStaticArgs) -> anyhow::Result<()> {
    let directory = args
        .directory
        .canonicalize()
        .with_context(|| format!("{} is not a directory", args.directory.display()))?;
    anyhow::ensure!(
        directory.is_dir(),
        "{} is not a directory",
        directory.display()
    );

    let port = match args.port {
        Some(Port::Auto) => 0,
        Some(Port::Number(port)) => port,
        None => args.bind.port.unwrap_or(8080),
    };

    let compression = if args.no_compression {
        muru_edge::compression::Compression::off()
    } else {
        muru_edge::compression::Compression::default()
    };
    let access_log = access_log_config(
        &admin::chosen("--access-log", &args.access_log)?,
        &[],
        ProjectLists::default(),
        args.access_log_file.as_deref(),
        muru_edge::access::Query::Keep,
        true,
    )?;
    let mut interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
        .context("installing the SIGINT handler")?;
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .context("installing the SIGTERM handler")?;
    let edge = muru_edge::Edge::bind(muru_edge::Config {
        listen: SocketAddr::new(args.bind.ip, port),
        app: "static".to_owned(),
        release: String::new(),
        sockets: Vec::new(),
        groups: Vec::new(),
        asked: muru_edge::RequestLimits::default(),
        max_queued_requests: 0,
        mounts: Vec::new(),
        static_dirs: Vec::new(),
        requests: Vec::new(),
        rewrite: Vec::new(),
        client_classes: Default::default(),
        accel_redirect: false,
        cgi_local_redirect: false,
        grpc_web_origins: Vec::new(),
        errors: Arc::new(muru_edge::errors::ErrorPolicy::default()),
        development: true,
        occasions: muru_edge::occasions::Setting::Calendar,
        access_log,
        limits: muru_edge::Limits::default(),
        compression: compression.clone(),
        trust: muru_edge::proxy::Trust::loopback(),
        https: None,
        spool: None,
        rate_buckets: None,
        recorder: None,
        tunnel: None,
    })
    .await
    .map_err(|error| explain_bind_error(error, SocketAddr::new(args.bind.ip, 0)))?;

    // One default host with one static route at /, as a snapshot would
    // describe it, so the same code serves here and under the daemon.

    let snapshot = muru_proto::edge::v1::Snapshot {
        version: 1,
        hosts: vec![muru_proto::edge::v1::Host {
            name: "static".to_owned(),
            default: true,
            ..Default::default()
        }],
        routes: vec![muru_proto::edge::v1::Route {
            host: "static".to_owned(),
            path: "/".to_owned(),
            static_dir: directory.display().to_string(),
            index: args.index.clone(),
            fallback_file: args.fallback.clone().unwrap_or_default(),
            ..Default::default()
        }],
        compression: Some(compression.to_message()),
        ..Default::default()
    };
    let routing = muru_edge::routing::Routing::from_snapshot(&snapshot, None).await?;
    edge.pools().apply(routing);
    println!(
        "muru: serving {} on http://{}",
        directory.display(),
        edge.local_addr()
    );
    let written = edge.access_log();
    let mut serving = tokio::spawn(edge.run());

    let outcome = tokio::select! {
        served = &mut serving => served.map_err(anyhow::Error::from).and_then(|result| result),
        _ = interrupt.recv() => Ok(()),
        _ = terminate.recv() => Ok(()),
    };

    // The lines of the last requests are written before it exits,
    // unless the destination has stalled.

    let _ = tokio::task::spawn_blocking(move || written.flush(Duration::from_secs(2))).await;
    outcome
}

#[derive(Args)]
struct RunArgs {
    /// The application as module:callable, or a project directory (or its
    /// pyproject.toml or muru.toml) whose [tool.muru] table names it.
    /// Without it, the project in --chdir or the current directory is used.
    #[arg(value_name = "ENTRYPOINT or PATH")]
    app: Option<String>,

    /// The application's name, in metrics, logs and the commands
    /// (default: `[project] name` from pyproject.toml, else the
    /// entrypoint's top-level module).
    #[arg(long, value_name = "NAME")]
    name: Option<String>,

    #[command(flatten)]
    label: instances::LabelArgs,

    /// The interface the entrypoint speaks: auto (detected from the
    /// callable), wsgi, asgi, or grpc for a function that registers gRPC
    /// services.
    #[arg(long, value_name = "NAME")]
    interface: Option<muru_config::Interface>,

    /// The entrypoint is a factory, called in each worker after post_fork
    /// to get the application.
    #[arg(long)]
    factory: bool,

    /// Address to listen on, as IP or IP:PORT.
    #[arg(long, default_value = "127.0.0.1", value_parser = parse_bind)]
    bind: Bind,

    /// Port for HTTP (default 8080), or auto to pick free ports and print
    /// them.
    #[arg(long, value_parser = parse_port)]
    port: Option<Port>,

    /// Worker processes forked from the preloaded host (default 1).
    #[arg(long)]
    processes: Option<usize>,

    /// Application threads per worker (default 4).
    #[arg(long)]
    threads: Option<usize>,

    /// Threads for synchronous code called from an ASGI application
    /// through sync_to_async or asyncio.to_thread (default 8).
    #[arg(long, value_name = "N")]
    sync_threads: Option<usize>,

    /// The event loop ASGI and gRPC applications run on: asyncio,
    /// Python's own and the default, or uvloop, which the project's
    /// environment must have installed. It does nothing for WSGI.
    #[arg(long = "loop", value_name = "LOOP")]
    event_loop: Option<muru_config::EventLoop>,

    /// Requests an ASGI worker's event loop takes at once (default 1000).
    #[arg(long, value_name = "N")]
    concurrency: Option<usize>,

    /// How long a thread computing in Python keeps the GIL once another
    /// waits for it, for example 2ms (default Python's own, 5ms). A
    /// value the application's own code sets holds over it.
    #[arg(long, value_name = "DURATION", value_parser = muru_config::parse_switch_interval)]
    switch_interval: Option<u64>,

    /// Import the application in the host before forking: auto preloads
    /// when the import is fork-safe and imports per worker otherwise, true
    /// fails instead, false imports in each worker (default auto).
    #[arg(long, value_name = "MODE")]
    preload: Option<muru_config::Preload>,

    /// Module providing the lifecycle hooks: on_load, pre_fork, post_fork,
    /// on_ready, on_drain, on_exit and on_reopen_logs.
    #[arg(long)]
    hooks: Option<String>,

    /// Which requests the access log writes, as a list of request
    /// filters separated by commas: errors, http-errors,
    /// http-errors:STATUS (4xx, 5xx or one such as 404),
    /// websocket-errors, slow (a second or more), slow:DURATION or
    /// path:PATTERN, or all (the default) or none alone.
    #[arg(long, value_name = "FILTERS", value_delimiter = ',')]
    access_log: Option<Vec<String>>,

    /// Write the access log to this file, as JSON lines, in place of the
    /// terminal; a relative path is the project's.
    #[arg(long, value_name = "PATH")]
    access_log_file: Option<PathBuf>,

    /// Leave the requests that match these request filters out of the
    /// access log, for example path:/healthz. Repeatable.
    #[arg(
        long = "access-log-exclude",
        value_name = "FILTERS",
        value_delimiter = ','
    )]
    access_log_exclude: Vec<String>,

    /// What the access log keeps of each request's query string: keep (the
    /// default), mask (the values of secret parameters such as token, as
    /// ***) or drop (the path alone).
    #[arg(long, value_name = "WHAT")]
    access_log_query: Option<String>,

    /// The largest request body the application may ask for, for
    /// example 1GB or 512KB (KB, MB and GB are powers of 1024): a cap,
    /// 100MB by default, on the max_body_size of its settings and its
    /// requests rules. A request has 10MB where the application asks
    /// for nothing.
    #[arg(long, value_name = "SIZE", value_parser = muru_config::parse_size)]
    max_body_size: Option<u64>,

    /// The largest WebSocket message the application may ask for a
    /// client to send, for example 256MB: a cap, 64MB by default, on
    /// the websocket_max_message_size of its settings and its requests
    /// rules. A socket takes messages of 1MB where the application
    /// asks for nothing, and is closed with 1009 for a larger one.
    #[arg(long, value_name = "SIZE", value_parser = muru_config::parse_size)]
    websocket_max_message_size: Option<u64>,

    /// Set a timeout as NAME=DURATION. Four are caps on what the
    /// application may ask for a request in its settings and its
    /// requests rules, each with what a request has where nothing is
    /// asked: queue (30s, and 5s), deadline (10m, and 60s), body_idle
    /// (5m, and 60s) and response_idle (5m, and 60s). The others are
    /// values: header_read (30s), keep_alive (20s) or keep_alive_proxy
    /// (75s) at the edge; soft (off), hard (off), hard_drain_grace
    /// (10s), shutdown (5s), websocket_drain_grace (0s), exit_grace
    /// (2s), loop_stall (10s), gil_stall (30s) or start (120s) in the
    /// host, which interrupts a request that runs past the soft
    /// timeout, replaces a worker whose request runs past the hard
    /// timeout, whose event loop stalls past loop_stall, or in which no
    /// thread has run Python for gil_stall, and kills a worker that has
    /// not started within start. Repeatable.
    #[arg(long = "timeout", value_name = "NAME=DURATION", value_parser = parse_timeout)]
    timeouts: Vec<(String, Duration)>,

    /// Open connections the listener holds at once (default 65536);
    /// beyond it clients get a fast 503.
    #[arg(long, value_name = "N")]
    max_connections: Option<usize>,

    /// Open connections one client address may hold (default 256; 0 for
    /// no limit).
    #[arg(long, value_name = "N")]
    max_connections_per_client: Option<usize>,

    /// Requests that may wait for a worker at once (default 2500; 0 for
    /// no limit); beyond it they get a 503 at once.
    #[arg(long, value_name = "N")]
    max_queued_requests: Option<usize>,

    /// Requests served on one connection before it is closed (default 0,
    /// no limit).
    #[arg(long, value_name = "N")]
    max_requests_per_connection: Option<u64>,

    /// The most uploads the edge receives for the application may hold on
    /// disk at once, for example 2GB (default 1GB).
    #[arg(long, value_name = "SIZE", value_parser = muru_config::parse_size)]
    spool_quota: Option<u64>,

    /// Replace a worker after this many requests, with jitter.
    #[arg(long, value_name = "N")]
    max_requests: Option<u64>,

    /// Replace a worker after this long, for example 1h, with jitter.
    #[arg(long, value_name = "DURATION", value_parser = muru_config::parse_duration)]
    max_lifetime: Option<Duration>,

    /// Workers a group may run over its count while workers are swapped
    /// (default 1): a replacement starts before the old worker stops
    /// while the group is within it, and with 0 the old worker stops
    /// first.
    #[arg(long, value_name = "N")]
    max_surge: Option<u32>,

    /// Workers a group may run under its count while workers are
    /// swapped (default 0).
    #[arg(long, value_name = "N")]
    max_unavailable: Option<u32>,

    /// A memory setting as KEY=VALUE: measure (uss, pss or rss),
    /// soft_limit (for example 800MB), soft_for (2m), reclaim_first
    /// (true), hard_limit (1200MB) or check_interval (5s). Repeatable.
    #[arg(long = "memory", value_name = "KEY=VALUE", value_parser = parse_memory_setting)]
    memory: Vec<(String, String)>,

    /// Address for the read-only dashboard on loopback, or off. On at
    /// 127.0.0.1:8081 by default, off with --public unless given.
    #[arg(long, value_name = "ADDRESS")]
    dashboard: Option<String>,

    /// Open the application in the browser on this machine once the run
    /// first answers; not again when it reloads.
    #[arg(long)]
    open: bool,

    /// Do not compress responses; they are compressed for
    /// clients that accept br, zstd or gzip otherwise.
    #[arg(long)]
    no_compression: bool,

    /// Do not measure the CPU time of each request on an application
    /// thread, for the metrics, the access log and the records of
    /// requests.
    #[arg(long)]
    no_request_cpu: bool,

    /// Insert the debug toolbar into the application's HTML pages: a
    /// badge for the request that produced each page, opening to its
    /// timing, routing, response, logs, errors and connection. Off under
    /// --public.
    #[arg(long, conflicts_with = "no_toolbar")]
    toolbar: bool,

    /// No toolbar for this run, over a run table or muru.local.toml that
    /// turns it on.
    #[arg(long)]
    no_toolbar: bool,

    /// Put the full UTC time in front of every line on the terminal.
    /// Access log lines carry the request's time either way.
    #[arg(long)]
    timestamps: bool,

    /// Leave the time off application lines when the project's run table
    /// turns timestamps on.
    #[arg(long)]
    no_timestamps: bool,

    /// Trace this run with wrapture, with the configuration wrapture
    /// finds itself, over the settings files' tracing.
    #[arg(long, conflicts_with = "no_tracing")]
    tracing: bool,

    /// No tracing for this run, over settings files that turn it on.
    #[arg(long)]
    no_tracing: bool,

    /// Record the import report of each load of this run, over the
    /// settings files' import_report.
    #[arg(long, conflicts_with = "no_import_report")]
    import_report: bool,

    /// No import report for this run, over settings files that turn it
    /// on.
    #[arg(long)]
    no_import_report: bool,

    /// Serve an address other than loopback. Development behaviors are
    /// then off (no tracebacks in error pages, the 10MB body limit, no
    /// dashboard unless asked for), but this is still not the supported
    /// way to run in production, which is the daemon's job.
    #[arg(long)]
    public: bool,

    /// Give the run a public HTTPS address for as long as it runs, from
    /// a cloudflared quick tunnel: a random name under trycloudflare.com,
    /// with no account. Requests through it need an entry link, which
    /// the run prints and muructl preview gives more of, unless the
    /// project's tunnel settings open it or some of its paths. Needs
    /// cloudflared installed.
    #[arg(long)]
    tunnel: bool,

    /// Show one of the traceback page's seasonal themes whatever the
    /// date, by name, or off for none. Hidden: finding it is the point.
    #[arg(long, hide = true, value_name = "NAME", value_parser = muru_edge::occasions::Setting::parse)]
    easter_egg: Option<muru_edge::occasions::Setting>,

    /// Serve HTTPS as well, on --https-port, with a development certificate
    /// unless --tls-cert is given.
    #[arg(long, conflicts_with = "no_https")]
    https: bool,

    /// Do not serve HTTPS, whatever the project's run table says.
    #[arg(long)]
    no_https: bool,

    /// Serve HTTPS only: plain HTTP requests are redirected to it.
    #[arg(long, conflicts_with = "no_https_only")]
    https_only: bool,

    /// Serve plain HTTP too, whatever the project's run table says.
    #[arg(long)]
    no_https_only: bool,

    /// Port for HTTPS, on the address of --bind (default 8443, or auto
    /// when --port is auto).
    #[arg(long, value_parser = parse_port)]
    https_port: Option<Port>,

    /// Certificate chain to serve, PEM, instead of a development
    /// certificate, with --tls-key; a relative path is the project's.
    /// Or certs:NAME, a certificate of the store in the user state
    /// directory, alone. Implies --https.
    #[arg(long, value_name = "FILE")]
    tls_cert: Option<PathBuf>,

    /// Private key for --tls-cert, PEM; a relative path is the project's.
    #[arg(long, value_name = "FILE", requires = "tls_cert")]
    tls_key: Option<PathBuf>,

    /// Extra name for the development certificate, besides localhost,
    /// 127.0.0.1 and ::1. Repeatable.
    #[arg(long = "host", value_name = "NAME")]
    hosts: Vec<String>,

    /// A .env file of variables the run starts with, over the project's
    /// [tool.muru.env]; a relative path is the project's. None is read
    /// unless this or env_file in the run table names one.
    #[arg(long, value_name = "FILE")]
    env_file: Option<PathBuf>,

    /// Where the value of a secret the project names comes from for
    /// this run, as NAME=env:VARIABLE or NAME=file:PATH, over the
    /// [secrets] of muru.local.toml. Repeatable.
    #[arg(long = "secret", value_name = "NAME=BINDING")]
    secrets: Vec<String>,

    /// Start the application's host, workers, commands and services from
    /// a clean environment: PATH, HOME, USER, LOGNAME, LANG, LC_*, TZ and
    /// TMPDIR, what pass_env names, the project's [tool.muru.env] and
    /// what Muru sets, in place of everything this command was started
    /// with.
    #[arg(long, conflicts_with = "no_clean_env")]
    clean_env: bool,

    /// Pass everything this command was started with on to the
    /// application for this run, over a run table or muru.local.toml that
    /// sets clean_env.
    #[arg(long)]
    no_clean_env: bool,

    /// A variable a clean environment lets through, by name, or a name
    /// with a * suffix such as 'AWS_*', added to pass_env in the run
    /// table and muru.local.toml. Repeatable.
    #[arg(long = "pass-env", value_name = "NAME")]
    pass_env: Vec<String>,

    /// Print the settings the run would use, each with where it came
    /// from, in the shape of the project's file, and exit.
    #[arg(long)]
    print_config: bool,

    /// Set by `muructl detour run`, whose run has no listener of its own
    /// (section 13.12).
    #[arg(skip)]
    detour: bool,

    /// Set by `muructl serve`, which gives the run its caps on a request
    /// as options whichever of its layers set them: the layer that set
    /// each, for the status (section 4.6, issue 1262).
    #[arg(skip)]
    cap_sources: CapSources,

    /// Set by `muructl serve` likewise: which entries of the access
    /// log's lists are the project's own (section 11.2).
    #[arg(skip)]
    project_lists: ProjectLists,

    /// One process and one thread, serving without forking, for debuggers.
    /// Implies --processes 1 --threads 1.
    #[arg(long)]
    single: bool,

    /// A directory of the application's own files the edge serves under
    /// a path prefix, as PREFIX=DIR, with DIR source:SUBDIR or relative
    /// for a directory in the project, static:, media: or an absolute
    /// path, over the [[static]] entries of muru.local.toml and the
    /// project by prefix. Repeatable.
    #[arg(long = "static", value_name = "PREFIX=DIR", value_parser = statics::parse_short)]
    static_dirs: Vec<muru_config::StaticDir>,

    /// Start a new release when a watched source file changes: the
    /// default in development mode, so this turns it back on over a run
    /// table that turned it off.
    #[arg(long, conflicts_with = "no_reload")]
    reload: bool,

    /// Do not reload on changes for this run; reload = false in the
    /// project's run table or muru.local.toml turns it off for good.
    #[arg(long)]
    no_reload: bool,

    /// Which of the project's services run beside the application: all
    /// (the default, those that start automatically), none, or their
    /// names, separated by commas.
    #[arg(
        long = "services",
        value_name = "NAMES",
        value_delimiter = ',',
        conflicts_with = "no_services"
    )]
    services: Vec<String>,

    /// Run none of the project's services; services = false in the
    /// project's run table or muru.local.toml turns them off for good.
    #[arg(long)]
    no_services: bool,

    /// When the environment is built from uv.lock: auto (the default)
    /// builds a missing .venv and leaves an existing one alone, always
    /// also builds before the start, never builds nothing; a bare --build
    /// means always. The project's [tool.muru.build] or muru.local.toml
    /// sets it for good.
    #[arg(long, value_name = "MODE", num_args = 0..=1, default_missing_value = "always")]
    build: Option<String>,

    /// Directory to watch for changes, relative to the project; defaults
    /// to the project itself. Repeatable.
    #[arg(long = "reload-dir", value_name = "DIR")]
    reload_dir: Vec<PathBuf>,

    /// Files that count as source besides `**/*.py`, relative to a
    /// watched directory, such as `**/*.html`. Repeatable.
    #[arg(long = "reload-include", value_name = "GLOB")]
    reload_include: Vec<String>,

    /// Files that never trigger a reload, besides editor files; an
    /// exclude wins over an include, so `**/*.py` here watches the
    /// included patterns alone. Virtualenvs, `__pycache__`, `.git` and
    /// what `.gitignore` names are never watched. Repeatable.
    #[arg(long = "reload-exclude", value_name = "GLOB")]
    reload_exclude: Vec<String>,

    /// The interpreter: a path (a relative one with a directory in it is
    /// the project's), or a version request such as 3.13, 3.14t or >=3.12
    /// that uv resolves.
    /// Without it: the active virtualenv, else the project's .venv, else
    /// the project's own request (python in [tool.muru], .python-version,
    /// requires-python), else python3 on PATH.
    #[arg(long, value_name = "PATH or VERSION")]
    python: Option<String>,

    /// Directory to run the host in, added to the module search path; a
    /// relative path is taken from the directory the command runs in.
    #[arg(long)]
    chdir: Option<PathBuf>,

    /// The application's data directory, given to it as MURU_DATA_DIR
    /// with its media and uploads parts made in it, a relative one taken
    /// from the project (default: runs/NAME-HASH/data in the user state
    /// directory, kept between runs and never in the project).
    #[arg(long, value_name = "DIR")]
    data_dir: Option<PathBuf>,

    /// Where one of the project's named places is, as NAME=DIR, over
    /// [tool.muru.run.places] and the [places] table of muru.local.toml.
    /// DIR is an absolute path, or a relative one, which is a directory
    /// in the project with no .. in it, and NAME:SUBDIR names a
    /// directory in another place. Repeatable.
    #[arg(long = "place", value_name = "NAME=DIR", value_parser = parse_place_setting)]
    places: Vec<(String, String)>,

    /// The value of one of the project's named values, as NAME=VALUE,
    /// over [tool.muru.run.vars] and the [vars] table of
    /// muru.local.toml; in VALUE, ${place:NAME} is a place's path,
    /// ${var:NAME} another named value and $$ a dollar sign. Repeatable.
    #[arg(long = "var", value_name = "NAME=VALUE", value_parser = parse_var_setting)]
    vars: Vec<(String, String)>,

    /// Edge-to-worker link: unix (sockets in a run directory) or tcp
    /// (loopback ports from --tcp-base-port), the latter for experiments.
    #[arg(long, default_value = "unix")]
    link: Link,

    /// First loopback port for the tcp link; each worker takes the next one.
    #[arg(long, default_value_t = 9100)]
    tcp_base_port: u16,
}

/// The --bind value: an address with or without a port.
#[derive(Debug, Clone, Copy)]
struct Bind {
    ip: IpAddr,
    port: Option<u16>,
}

fn parse_bind(text: &str) -> Result<Bind, String> {
    // Issue 1334: an IPv4-mapped address is the IPv4 address it carries,
    // so a mapped loopback address is loopback to the check below.

    if let Ok(address) = muru_config::listen::tcp(text) {
        return Ok(Bind {
            ip: address.ip(),
            port: Some(address.port()),
        });
    }

    text.parse::<IpAddr>()
        .map(|ip| Bind {
            ip: ip.to_canonical(),
            port: None,
        })
        .map_err(|_| format!("{text:?} is not an address such as 127.0.0.1 or 127.0.0.1:9000"))
}

/// A port setting: a number, or auto for a free one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Port {
    Auto,
    Number(u16),
}

fn parse_port(text: &str) -> Result<Port, String> {
    if text.eq_ignore_ascii_case("auto") {
        return Ok(Port::Auto);
    }

    text.parse::<u16>()
        .map(Port::Number)
        .map_err(|_| format!("{text:?} is not a port number or auto"))
}

/// The HTTP and HTTPS addresses to bind (section 13.1): --port wins over a
/// port in --bind, then 8080; --https-port, else auto when --port is auto,
/// else 8443. Port 0 asks the system for a free one.
fn addresses(args: &RunArgs, serving: &Serving) -> (SocketAddr, SocketAddr) {
    const HTTP: u16 = 8080;
    const HTTPS: u16 = 8443;

    let http = match serving.port {
        Some(Port::Auto) => 0,
        Some(Port::Number(port)) => port,
        None => args.bind.port.unwrap_or(HTTP),
    };

    let https = match serving.https_port {
        Some(Port::Auto) => 0,
        Some(Port::Number(port)) => port,
        None if serving.port == Some(Port::Auto) => 0,
        None => HTTPS,
    };

    (
        SocketAddr::new(args.bind.ip, http),
        SocketAddr::new(args.bind.ip, https),
    )
}

/// Whether the project's .gitignore, when it has one, names `file`; a
/// project without one has nothing to say.
fn gitignore_covers(project: &Path, file: &str) -> bool {
    let gitignore = project.join(".gitignore");

    if !gitignore.is_file() {
        return true;
    }

    let mut builder = ignore::gitignore::GitignoreBuilder::new(project);

    if builder.add(&gitignore).is_some() {
        return true;
    }

    builder
        .build()
        .map(|rules| rules.matched(project.join(file), false).is_ignore())
        .unwrap_or(true)
}

/// Turn a failure to bind into advice: which port, who holds it when that
/// can be found out, and what to do.
fn explain_bind_error(error: anyhow::Error, https: SocketAddr) -> anyhow::Error {
    let Some(bind) = error.downcast_ref::<muru_edge::BindError>() else {
        return error;
    };

    if bind.source.kind() != std::io::ErrorKind::AddrInUse {
        return error;
    }

    let (address, port) = (bind.address, bind.address.port());

    let flag = if address == https {
        "--https-port"
    } else {
        "--port"
    };

    // Section 13.8: another instance of Muru's is named as an instance,
    // and only another program by what lsof or ss say of it.

    match muru_controller::registry::in_use_by(address, &format!("choose another with {flag}")) {
        Some(message) => anyhow::anyhow!(message),
        None => anyhow::anyhow!(
            "port {port} on {} is in use; choose another with {flag} ({flag} auto picks a free one)",
            address.ip()
        ),
    }
}

/// Turn a failure to serve the dashboard into advice, as for the HTTP
/// port: who holds its address when that can be found out, and what to
/// do instead (issue 750).
fn explain_dashboard_error(error: anyhow::Error, address: &str) -> anyhow::Error {
    let in_use = error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::AddrInUse)
    });

    if !in_use {
        return error.context(format!("the dashboard cannot be served on {address}"));
    }

    let parsed = muru_config::listen::tcp(address).ok();
    let instead = "choose another address with --dashboard ADDRESS, or turn it off with \
                   --dashboard off";

    if let Some(holder) = parsed.and_then(|bound| {
        muru_controller::registry::holder_of(
            &muru_controller::registry::readable_registries(),
            bound,
        )
    }) {
        return anyhow::anyhow!(
            "the dashboard's address {address} is in use by {}; {instead}, or {}",
            holder.describe(),
            holder.stop_hint()
        );
    }

    let holder = parsed.and_then(|bound| muru_controller::registry::port_holder(bound.port()));

    match holder {
        Some(holder) => anyhow::anyhow!(
            "the dashboard's address {address} is in use by {holder}; {instead}, or stop that \
             process"
        ),
        None => anyhow::anyhow!("the dashboard's address {address} is in use; {instead}"),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum Link {
    Unix,
    Tcp,
}

/// What a command is, for choosing its instance (section 13.8): whether
/// only a daemon answers it, so a development run of the directory is not
/// preferred over muru.local.toml, and what it changes, said when a name
/// chose the instance.
fn running(command: &Command) -> admin::Running {
    let words: Vec<String> = std::env::args()
        .skip(1)
        .take_while(|word| !word.starts_with('-'))
        .take(2)
        .collect();
    let change = |changes: bool| changes.then(|| format!("sending muructl {}", words.join(" ")));

    match command {
        Command::Deploy(args) => admin::Running {
            daemon_only: true,
            change: Some(match args.app() {
                Some(app) => format!("deploying {app}"),
                None => "deploying the project's application".to_owned(),
            }),
            project: Some(args.source()),
        },
        Command::Apply(_)
        | Command::Rollback { .. }
        | Command::Drain { .. }
        | Command::Maintenance { .. } => admin::Running {
            daemon_only: true,
            change: change(true),
            project: None,
        },
        Command::App { .. }
        | Command::Release { .. }
        | Command::Rollout { .. }
        | Command::Overlay { .. }
        | Command::Secret { .. } => {
            let reads = matches!(
                words.get(1).map(String::as_str),
                Some("list" | "show" | "status" | "wait" | "preview")
            );

            admin::Running {
                daemon_only: true,
                change: change(!reads),
                project: None,
            }
        }
        Command::Host { .. }
        | Command::Route { .. }
        | Command::Upstream { .. }
        | Command::Condition { .. } => admin::Running {
            daemon_only: true,
            ..admin::Running::default()
        },
        Command::Service { command } => admin::Running {
            change: command.change(),
            ..admin::Running::default()
        },
        Command::Tunnel { command } => admin::Running {
            daemon_only: true,
            change: Some(command.change()),
            project: None,
        },
        Command::Open(args) => admin::Running {
            daemon_only: args.app().is_some(),
            ..admin::Running::default()
        },
        Command::Detour { .. } | Command::Preview(_) => admin::Running {
            daemon_only: true,
            ..admin::Running::default()
        },
        Command::Scale(_) | Command::Restart(_) | Command::Logging { .. } => admin::Running {
            change: change(words.get(1).map(String::as_str) != Some("status")),
            ..admin::Running::default()
        },
        _ => admin::Running::default(),
    }
}

/// The label a command that starts an instance was given with --label.
fn label_of(command: &Command) -> Option<&str> {
    let label = match command {
        Command::Run(args) => &args.label,
        Command::Detour {
            command: detour::DetourCommand::Run(args),
        } => &args.label,
        Command::Serve(args) => &args.label,
        Command::Up(args)
        | Command::Daemon {
            command: admin::DaemonCommand::Run(args) | admin::DaemonCommand::Start(args),
        } => &args.label,
        _ => return None,
    };

    label.label.as_deref()
}

/// What muructl logs when MURU_LOG does not say: its own lines and
/// every crate's warnings, the MCP library's chatter left out.
const DEFAULT_LOG: &str = "info,rmcp=warn";

/// Whether a command goes on when the reader of its output has gone: one
/// that serves, or starts and looks after other processes, stops in its
/// own way. Every other command only prints, and ends when its reader
/// goes, as SIGPIPE ends other command-line tools.
fn outlives_its_reader(command: &Command) -> bool {
    matches!(
        command,
        Command::Run(_)
            | Command::Detour {
                command: detour::DetourCommand::Run(_),
            }
            | Command::Serve(_)
            | Command::ServeStatic(_)
            | Command::Exec(_)
            | Command::Mcp { .. }
            | Command::Edge { .. }
            | Command::Relay { .. }
            | Command::Daemon {
                command: admin::DaemonCommand::Run(_),
            }
            | Command::Commands {
                command: admin::CommandCommand::Run(_),
            }
            | Command::Debug {
                command: admin::DebugCommand::Attach(_),
            }
    )
}

/// Whether a command serves connections, or starts and looks after the
/// processes that do: the ones whose limit on open files is raised when
/// they start (section 4.18, ADR 0144).
fn serves(command: &Command) -> bool {
    matches!(
        command,
        Command::Run(_)
            | Command::Detour {
                command: detour::DetourCommand::Run(_),
            }
            | Command::Serve(_)
            | Command::ServeStatic(_)
            | Command::Edge { .. }
            | Command::Daemon {
                command: admin::DaemonCommand::Run(_),
            }
    )
}

/// The change made to the limit on open files, kept for `muructl serve`
/// to report.
pub(crate) static OPEN_FILES_RAISED: std::sync::OnceLock<muru_common::open_files::Raised> =
    std::sync::OnceLock::new();

/// Say that the limit on open files was raised.
pub(crate) fn open_files_raised(raised: muru_common::open_files::Raised) {
    tracing::info!(
        "the limit on open files was raised from {} to {}",
        raised.from,
        raised.to
    );
}

fn main() -> anyhow::Result<()> {
    // Section 6.10: as a container's PID 1, muructl forks first and the
    // parent stays as the init; everything below is the child.

    init::become_init();

    // Section 2.1: room for the process's title beyond its arguments,
    // taken while nothing but this thread runs (issue 606).

    muru_common::title::reserve();

    // Section 13.8 (issue 1026): a location variable with a relative value
    // names a place from the directory this command runs in, and is set
    // back as that absolute path, so everything that reads it later, here
    // and in every process started with this environment, means one place
    // wherever it runs.

    for (variable, path) in
        muru_controller::locations::relative_location_variables(|name| std::env::var_os(name))
    {
        // SAFETY: no other thread exists yet; the runtime is built after
        // this, and nothing above starts a thread.

        unsafe {
            std::env::set_var(variable, path);
        }
    }

    // A panic is reported as one of Muru's lines, stamped in a log file
    // as every other line there is (section 11.8).

    muru_common::log::install_panic_hook();

    // The MCP library's own events stay at warnings unless MURU_LOG says
    // otherwise, and the warning it gives for each refused tool call,
    // with the error in Rust's debug form, is left to the server's own
    // line (section 10.11).

    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(|| log_format::Routed)
                .event_format(log_format::Layout)
                .with_filter(
                    tracing_subscriber::EnvFilter::try_from_env("MURU_LOG")
                        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(DEFAULT_LOG)),
                )
                .with_filter(tracing_subscriber::filter::filter_fn(|metadata| {
                    !mcp::is_refusal_echo(metadata)
                })),
        )
        .init();

    // Section 13.14: a command muructl does not have is an external
    // one's, muructl-NAME beside this executable or on PATH, which takes
    // this process's place. Only a command line that needs them has the
    // external commands looked for.

    let argv = muru_common::title::args_os();

    if let Some(error) = external::dispatch(&Cli::command(), &argv) {
        return Err(error);
    }

    let matches = external::with_external(Cli::command(), &argv).get_matches_from(&argv);
    let cli = Cli::from_arg_matches(&matches).unwrap_or_else(|error| error.exit());

    // Section 13.8: what the command is, for choosing the instance it
    // reaches and saying where a change went.

    admin::set_running(running(&cli.command));

    // Section 4.18 (issue 1356, ADR 0144): a process that serves holds a
    // descriptor or two for every connection, so its soft limit on open
    // files goes up to the hard one before anything is started, and the
    // hosts, the workers and the edge it starts inherit that.

    if serves(&cli.command)
        && let Some(raised) = muru_common::open_files::raise()
    {
        // muructl serve says so once its lines go where it sends them, in
        // the format asked for (section 13.9).

        if matches!(cli.command, Command::Serve(_)) {
            let _ = OPEN_FILES_RAISED.set(raised);
        } else {
            open_files_raised(raised);
        }
    }

    // Section 13.9: nothing muructl serve runs installs or downloads.

    if matches!(cli.command, Command::Serve(_)) {
        // SAFETY: no other thread exists yet; the runtime below is built
        // after this, and the tracing subscriber starts none.

        unsafe {
            std::env::set_var("UV_OFFLINE", "1");
            std::env::set_var("UV_PYTHON_DOWNLOADS", "never");
        }
    }

    // Issue 868: --label is the label MURU_INSTANCE_LABEL gives, set where
    // the instance's record and every process it starts read it, a
    // daemon started in the background included.

    if let Some(label) = label_of(&cli.command) {
        // SAFETY: no other thread exists yet, as above.

        unsafe {
            std::env::set_var(muru_controller::registry::LABEL_VARIABLE, label);
        }
    }

    // Section 11.3: a relay runs beside every host and brings its own
    // small runtime, so it starts none of this one's threads.

    let command = match cli.command {
        Command::Relay {
            command: RelayCommand::Run(args),
        } => {
            return muru_controller::relay::run(muru_controller::relay::RelayArgs {
                connect: args.connect,
                control: args.control,
                host_output_fd: args.host_output_fd,
                log_file: args.log_file,
                also_log_file: args.also_log_file,
                queue: args.queue,
                overflow: args.on_overflow,
                release: args.release,
                exec: args.record.map(|record| muru_controller::relay::Exec {
                    argv: args.program,
                    record,
                    tag: args.tag,
                    stdout_tag: args.stdout_tag,
                    name: args.name,
                    stop_signal: args.stop_signal,
                    stop_group: args.stop_group,
                }),
            });
        }
        other => other,
    };

    // A command that only prints ends when its reader goes, as other
    // command-line tools do (issue 608).

    if !outlives_its_reader(&command) {
        muru_common::log::end_when_reader_goes(init::end_by_sigpipe);
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let json = asks_for_json(muru_common::title::args_os().into_iter());

    let result = match command {
        Command::Run(args) => runtime.block_on(run(*args)),
        Command::Detour { command } => match command {
            detour::DetourCommand::Run(args) => runtime.block_on(detour::run(*args)),
            detour::DetourCommand::Traffic(args) => runtime.block_on(detour::traffic(args)),
            detour::DetourCommand::List(args) => runtime.block_on(detour::list(args)),
        },
        Command::Serve(args) => runtime.block_on(serve::serve(*args)),
        Command::Probe(args) => serve::probe(args),
        Command::Build(args) => runtime.block_on(provision::build(*args)),
        Command::Check(args) => exit_with(runtime, check(*args)),
        Command::ServeStatic(args) => runtime.block_on(serve_static(*args)),
        Command::Daemon {
            command:
                admin::DaemonCommand::Status {
                    socket,
                    files,
                    output,
                },
        } => exit_with(runtime, admin::daemon_status(socket, files, output.json)),
        Command::Daemon {
            command: admin::DaemonCommand::Config { command },
        } => exit_with(runtime, daemon_config::run(command)),
        Command::Daemon {
            command: admin::DaemonCommand::Reset(args),
        } => exit_with(runtime, async move { daemon_reset::reset(*args) }),
        Command::Daemon { command } => runtime.block_on(async move {
            match command {
                admin::DaemonCommand::Run(args) => admin::daemon_run(args).await,
                admin::DaemonCommand::Start(args) => admin::daemon_start(args).await,
                admin::DaemonCommand::Stop {
                    shutdown,
                    timeout,
                    socket,
                    files,
                } => admin::daemon_stop(socket, files, shutdown, timeout).await,
                admin::DaemonCommand::Reload { socket, output, .. } => {
                    admin::daemon_reload(socket, output.json).await
                }
                admin::DaemonCommand::Upgrade {
                    timeout,
                    socket,
                    files,
                } => admin::daemon_upgrade(socket, files, timeout).await,
                admin::DaemonCommand::Restart {
                    timeout,
                    socket,
                    files,
                } => admin::daemon_restart(socket, files, timeout).await,
                admin::DaemonCommand::Status { .. } => {
                    unreachable!("daemon status is matched on its own")
                }
                admin::DaemonCommand::Config { .. } => {
                    unreachable!("daemon config is matched on its own")
                }
                admin::DaemonCommand::Reset(_) => {
                    unreachable!("daemon reset is matched on its own")
                }
            }
        }),
        Command::Up(args) => runtime.block_on(admin::up(args)),
        Command::Debug { command } => runtime.block_on(admin::debug(command)),
        Command::Open(args) => runtime.block_on(open::open(*args)),
        Command::Preview(args) => runtime.block_on(preview::preview(*args)),
        Command::Doctor(args) => exit_with(runtime, doctor::doctor(*args)),
        Command::Instance { command } => match command {
            instances::InstanceCommand::List(args) => exit_with(runtime, instances::list(args)),
            instances::InstanceCommand::Prune(args) => runtime.block_on(instances::prune(args)),
            instances::InstanceCommand::Create(args) => instances::create(args),
            instances::InstanceCommand::Remove(args) => instances::remove_instance(args),
        },
        Command::Cache { command } => runtime.block_on(async move {
            match command {
                admin::CacheCommand::List(args) => admin::cache_list(*args).await,
                admin::CacheCommand::Prune(args) => admin::cache_prune(*args).await,
                admin::CacheCommand::Clear(args) => admin::cache_clear(*args).await,
            }
        }),
        Command::Runtime { command } => runtime.block_on(provision::run(command)),
        Command::Secret { command } => runtime.block_on(admin::secret(command)),
        Command::Tunnel { command } => runtime.block_on(admin::tunnel(command)),
        Command::Cert { command } => runtime.block_on(admin::cert(command)),
        Command::Logging { command } => runtime.block_on(admin::logging(command)),
        Command::Deploy(args) => exit_with(runtime, admin::deploy(*args)),
        Command::Render(args) => runtime.block_on(render::render(*args)),
        Command::Completion(args) => completion::completion(&args, &mut Cli::command()),
        Command::Project {
            command: project::ProjectCommand::Show(args),
        } => project::show(&args),
        Command::Source {
            command: source::SourceCommand::List(args),
        } => source::list(&args),
        Command::Source {
            command: source::SourceCommand::Pack(args),
        } => runtime.block_on(source::pack(args)),
        Command::Source {
            command: source::SourceCommand::Stored(args),
        } => runtime.block_on(source::stored(args)),
        Command::App { command } => runtime.block_on(async move {
            match command {
                admin::AppCommand::List {
                    deployment,
                    socket,
                    output,
                } => admin::app_list(socket, output.json, deployment).await,
                admin::AppCommand::Remove(args) => admin::app_remove(*args).await,
                admin::AppCommand::Set(args) => admin::app_set(*args).await,
                admin::AppCommand::Unset(args) => admin::app_unset(*args).await,
                admin::AppCommand::Show {
                    app,
                    socket,
                    output,
                } => admin::app_show(app, socket, output.json).await,
            }
        }),
        Command::Data {
            command: admin::DataCommand::Show(args),
        } => runtime.block_on(admin::data_show(*args)),
        Command::Data {
            command: admin::DataCommand::Check(args),
        } => exit_with(runtime, admin::data_check(*args)),
        Command::Release { command } => runtime.block_on(async move {
            match command {
                admin::ReleaseCommand::List {
                    app,
                    socket,
                    output,
                } => admin::release_list(app, socket, output.json).await,
                admin::ReleaseCommand::Prune(args) => admin::release_prune(*args).await,
                admin::ReleaseCommand::Remove(args) => admin::release_remove(*args).await,
                admin::ReleaseCommand::Show {
                    release,
                    socket,
                    output,
                } => admin::release_show(release, socket, output.json).await,
                admin::ReleaseCommand::Wait {
                    release,
                    states,
                    timeout,
                    socket,
                    output,
                } => admin::release_wait(release, states, timeout, socket, output.json).await,
            }
        }),
        Command::Host {
            command:
                admin::HostCommand::List {
                    deployment,
                    socket,
                    output,
                },
        } => runtime.block_on(admin::host_list(socket, output.json, deployment)),
        Command::Route {
            command:
                admin::RouteCommand::List {
                    deployment,
                    socket,
                    output,
                },
        } => runtime.block_on(admin::route_list(socket, output.json, deployment)),
        Command::Upstream {
            command:
                admin::UpstreamCommand::List {
                    deployment,
                    socket,
                    output,
                },
        } => runtime.block_on(admin::upstream_list(socket, output.json, deployment)),
        Command::Service { command } => match command {
            service::ServiceCommand::List {
                state,
                quiet,
                app,
                deployment,
                socket,
                output,
            } => runtime.block_on(service::list(
                socket,
                output.json,
                state,
                quiet,
                app,
                deployment,
            )),
            service::ServiceCommand::Status {
                named,
                socket,
                output,
            } => runtime.block_on(service::status(named, socket, output.json)),
            service::ServiceCommand::Start {
                named,
                index,
                wait,
                timeout,
                socket,
                output,
            } => runtime.block_on(service::start(
                named,
                index,
                wait,
                timeout,
                socket,
                output.json,
            )),
            service::ServiceCommand::Stop {
                named,
                index,
                timeout,
                kill,
                socket,
                output,
            } => runtime.block_on(service::stop(
                named,
                index,
                timeout,
                kill,
                socket,
                output.json,
            )),
            service::ServiceCommand::Restart {
                named,
                index,
                rolling,
                socket,
                output,
            } => runtime.block_on(service::restart(named, index, rolling, socket, output.json)),
            service::ServiceCommand::Logs {
                name,
                follow,
                lines,
                socket,
                output,
            } => runtime.block_on(service::logs(name, follow, lines, socket, output.json)),
            service::ServiceCommand::Signal {
                name,
                signal,
                index,
                socket,
                output,
            } => runtime.block_on(service::signal(name, signal, index, socket, output.json)),
        },
        Command::Rollback {
            app,
            socket,
            output,
        } => runtime.block_on(admin::rollback(app, socket, output.json)),
        Command::Drain {
            release,
            socket,
            output,
        } => runtime.block_on(admin::drain(release, socket, output.json)),
        Command::Rollout { command } => runtime.block_on(admin::rollout(command)),
        Command::Scale(args) => runtime.block_on(admin::scale(args)),
        Command::Restart(args) => runtime.block_on(admin::restart(args)),
        Command::Maintenance { command } => runtime.block_on(admin::maintenance(command)),
        Command::Dashboard { command } => runtime.block_on(admin::dashboard(command)),
        Command::Overlay { command } => runtime.block_on(admin::overlay(command)),
        Command::Condition { command } => runtime.block_on(admin::condition(command)),
        Command::Status {
            sizes,
            socket,
            processes,
            output,
        } => runtime.block_on(async move {
            let shown = if processes.processes {
                processes::show(&socket.endpoint()?, &processes, output.json).await
            } else {
                let app = processes
                    .app
                    .as_deref()
                    .map(|app| app.split_once('@').map_or(app, |(app, _)| app));
                admin::show_status(&socket.endpoint()?, app, sizes, output.json).await
            };

            // With nothing where it looked, how many instances the machine
            // has, so nothing running is told from nothing here.

            if let Err(error) = &shown
                && error.to_string().starts_with("nothing is listening")
                && !output.json
            {
                match instances::count_alive() {
                    0 => {}
                    1 => muru_common::muru_eprintln!(
                        "muructl instance list shows 1 instance on this machine"
                    ),
                    count => muru_common::muru_eprintln!(
                        "muructl instance list shows {count} instances on this machine"
                    ),
                }
            }

            shown
        }),
        Command::Apply(args) => exit_with(runtime, admin::apply(*args)),
        Command::Deployment { command } => match command {
            admin::DeploymentCommand::Export {
                name,
                dir,
                app,
                as_deployment,
                resolve_rollouts,
                json,
                socket,
            } => runtime.block_on(admin::config_export(
                admin::Exporting {
                    name,
                    dir,
                    app,
                    as_deployment,
                    resolve_rollouts,
                    json,
                },
                socket,
            )),
            admin::DeploymentCommand::Show {
                name,
                app,
                effective,
                socket,
                output,
            } => runtime.block_on(admin::config_show(
                name,
                app,
                effective,
                socket,
                output.json,
            )),
            admin::DeploymentCommand::Diff { file, json, socket } => {
                exit_with(runtime, admin::config_diff(file, json, socket))
            }
            admin::DeploymentCommand::List { socket, output } => {
                runtime.block_on(admin::deployment_list(socket, output.json))
            }
            admin::DeploymentCommand::Remove {
                name,
                data,
                dry_run,
                yes,
                socket,
            } => exit_with(
                runtime,
                admin::deployment_remove(name, data, dry_run, yes, socket),
            ),
        },
        Command::Events {
            follow,
            after,
            lines,
            types,
            app,
            level,
            since,
            socket,
            output,
        } => {
            let filter = admin::event_filter(types, app, level, since);
            runtime.block_on(admin::events(
                follow,
                after,
                lines,
                filter,
                socket,
                output.json,
            ))
        }
        Command::Logs(args) => runtime.block_on(async move {
            match args.command.clone() {
                Some(admin::LogsCommand::Reopen {
                    workers,
                    socket,
                    output,
                }) => admin::logs_reopen(workers, socket, output.json).await,
                Some(admin::LogsCommand::List(args)) => admin::logs_list(*args).await,
                Some(admin::LogsCommand::Truncate(args)) => admin::logs_truncate(*args).await,
                Some(admin::LogsCommand::Rotate(args)) => admin::logs_rotate(*args).await,
                Some(admin::LogsCommand::Prune(args)) => admin::logs_prune(*args).await,
                None => admin::logs(args).await,
            }
        }),
        Command::Metrics { socket, output } => {
            runtime.block_on(admin::metrics(socket, output.json))
        }
        Command::Websockets(args) => runtime.block_on(admin::websockets(args)),
        Command::Requests(args) => runtime.block_on(admin::requests(args)),
        Command::Filters(args) => runtime.block_on(admin::filters(args)),
        Command::Mcp { command } => runtime.block_on(mcp::run(command)),
        Command::Proto { command } => proto::run(command),
        Command::Exec(args) => exit_with(runtime, admin::exec(args)),
        Command::Commands {
            command: admin::CommandCommand::List(args),
        } => runtime.block_on(admin::command_list(*args)),
        Command::Commands {
            command: admin::CommandCommand::Run(args),
        } => exit_with(runtime, admin::command_run(*args)),
        Command::Commands {
            command: admin::CommandCommand::Runs(args),
        } => runtime.block_on(admin::command_runs(*args)),
        Command::Commands {
            command: admin::CommandCommand::Status(args),
        } => runtime.block_on(admin::command_status(*args)),
        Command::Commands {
            command: admin::CommandCommand::Logs(args),
        } => runtime.block_on(admin::command_logs(*args)),
        Command::Commands {
            command: admin::CommandCommand::Stop(args),
        } => runtime.block_on(admin::command_stop(*args)),
        Command::Edge {
            command: edge::EdgeCommand::Run(args),
        } => runtime.block_on(edge::run(*args)),
        Command::Relay { .. } => unreachable!("a relay runs before the runtime is built"),
    };

    // A command asked for JSON fails in JSON too: the sentence muructl
    // would print, on standard output, with the same exit status.
    // Otherwise the error is one of Muru's own lines, `muru: error:
    // MESSAGE: CAUSE`, on a terminal as elsewhere (issue 777), with the
    // time in front only where Muru's lines carry it (section 11.8: a
    // file such as daemon.log, or --timestamps), or a JSON record.

    let result = result.map_err(admin::told_of_own_instance);

    match result {
        Err(error) if json => {
            let failure = serde_json::json!({ "error": format!("{error:#}") });
            println!("{}", serde_json::to_string_pretty(&failure)?);
            std::process::exit(1)
        }
        Err(error) => {
            muru_common::muru_eprintln!("error: {error:#}");
            std::process::exit(1)
        }
        Ok(()) => Ok(()),
    }
}

/// Whether the command line gives --json, before any `--` that ends the
/// options. Only commands that print JSON take the flag, so a command line
/// clap accepted with it is one that asked for JSON.
fn asks_for_json(arguments: impl Iterator<Item = std::ffi::OsString>) -> bool {
    arguments
        .skip(1)
        .take_while(|argument| argument != "--")
        .any(|argument| argument == "--json")
}

/// Run a command whose result is an exit code (section 10.4: 0 for no
/// changes, 2 for changes planned, 1 for errors) and exit with it.
fn exit_with(
    runtime: tokio::runtime::Runtime,
    command: impl std::future::Future<Output = anyhow::Result<i32>>,
) -> anyhow::Result<()> {
    let code = runtime.block_on(command)?;

    if code == 0 {
        return Ok(());
    }

    drop(runtime);
    std::process::exit(code)
}

/// Parse NAME=DURATION for --timeout.
pub(crate) fn parse_timeout(text: &str) -> Result<(String, Duration), String> {
    let (name, duration) = text
        .split_once('=')
        .ok_or_else(|| format!("{text:?} is not NAME=DURATION, for example queue=5s"))?;
    let name = name.trim();
    if ![
        "queue",
        "deadline",
        "header_read",
        "body_idle",
        "response_idle",
        "keep_alive",
        "keep_alive_proxy",
        "soft",
        "hard",
        "hard_drain_grace",
        "shutdown",
        "websocket_drain_grace",
        "exit_grace",
        "loop_stall",
        "gil_stall",
        "start",
    ]
    .contains(&name)
    {
        return Err(format!(
            "{name:?} is not a timeout name: queue, deadline, header_read, body_idle, \
             response_idle, keep_alive, keep_alive_proxy, soft, hard, hard_drain_grace, \
             shutdown, websocket_drain_grace, exit_grace, loop_stall, gil_stall or start"
        ));
    }
    Ok((name.to_owned(), muru_config::parse_duration(duration)?))
}

/// Apply the edge's timeouts from --timeout settings to the limits.
pub(crate) fn apply_timeouts(limits: &mut muru_edge::Limits, timeouts: &[(String, Duration)]) {
    for (name, duration) in timeouts {
        match name.as_str() {
            "header_read" => limits.header_read_timeout = *duration,
            "keep_alive" => limits.keep_alive_timeout = *duration,
            "keep_alive_proxy" => limits.keep_alive_timeout_proxy = *duration,
            _ => {}
        }
    }
}

/// Parse PREFIX=DIR for --static: a path prefix below / and a directory.
pub(crate) fn parse_static_setting(text: &str) -> Result<(String, String), String> {
    let (prefix, directory) = text
        .split_once('=')
        .ok_or_else(|| format!("{text:?} is not PREFIX=DIR, for example /static/=source:static"))?;
    let entry = muru_config::StaticDir {
        path: prefix.trim().to_owned(),
        dir: directory.trim().to_owned(),
        ..Default::default()
    };
    muru_config::check_static(std::slice::from_ref(&entry))?;
    Ok((entry.path, entry.dir))
}

/// Parse NAME=VALUE for --var: a var's name and its value, which may be
/// empty.
pub(crate) fn parse_var_setting(text: &str) -> Result<(String, String), String> {
    let (name, value) = text
        .split_once('=')
        .ok_or_else(|| format!("{text:?} is not NAME=VALUE, for example queue=shop-default"))?;
    let name = name.trim();
    muru_config::vars::check_name(name)?;
    muru_config::vars::read(name, value)?;

    Ok((name.to_owned(), value.to_owned()))
}

/// Parse NAME=DIR for --place: a place's name and its directory.
pub(crate) fn parse_place_setting(text: &str) -> Result<(String, String), String> {
    let (name, directory) = text
        .split_once('=')
        .ok_or_else(|| format!("{text:?} is not NAME=DIR, for example datasets=/srv/datasets"))?;
    let (name, directory) = (name.trim(), directory.trim());
    muru_config::places::check_place_name(name)?;

    if directory.is_empty() {
        return Err(format!("{text:?} names no directory for {name}"));
    }

    Ok((name.to_owned(), directory.to_owned()))
}

/// Parse KEY=VALUE for --memory, checking the key and the value's form.
pub(crate) fn parse_memory_setting(text: &str) -> Result<(String, String), String> {
    let (key, value) = text
        .split_once('=')
        .ok_or_else(|| format!("{text:?} is not KEY=VALUE, for example soft_limit=800MB"))?;
    let (key, value) = (key.trim(), value.trim());

    match key {
        "measure" => {
            value
                .parse::<muru_config::Measure>()
                .map_err(|error| error.to_string())?;
        }
        "soft_limit" | "hard_limit" => {
            muru_config::parse_size(value)?;
        }
        "soft_for" | "check_interval" => {
            muru_config::parse_duration(value)?;
        }
        "reclaim_first" => {
            if !["true", "false"].contains(&value) {
                return Err(format!(
                    "reclaim_first must be true or false, not {value:?}"
                ));
            }
        }
        _ => {
            return Err(format!(
                "{key:?} is not a memory setting: measure, soft_limit, soft_for, reclaim_first, \
                 hard_limit or check_interval"
            ));
        }
    }

    Ok((key.to_owned(), value.to_owned()))
}

/// A --restart setting of a managed server as KEY=VALUE, checked as the
/// `restart` table's key of that name is.
pub(crate) fn parse_restart_setting(text: &str) -> Result<(String, String), String> {
    let (key, value) = text
        .split_once('=')
        .ok_or_else(|| format!("{text:?} is not KEY=VALUE, for example policy=on-failure"))?;
    let (key, value) = (key.trim(), value.trim());

    match key {
        "policy" => {
            value
                .parse::<muru_config::RestartMode>()
                .map_err(|error| error.to_string())?;
        }
        "success_exit_codes" => {
            for code in value.split(',') {
                code.trim().parse::<u8>().map_err(|_| {
                    format!("success_exit_codes: {code:?} is not an exit status, 0 to 255")
                })?;
            }
        }
        "delay" | "max_delay" | "stable_after" => {
            muru_config::parse_duration(value)?;
        }
        "give_up_after" => {
            value
                .parse::<u32>()
                .map_err(|_| format!("give_up_after: {value:?} is not a count"))?;
        }
        _ => {
            return Err(format!(
                "{key:?} is not a restart setting: policy, success_exit_codes, delay, max_delay, \
                 stable_after or give_up_after"
            ));
        }
    }

    Ok((key.to_owned(), value.to_owned()))
}

/// A --liveness setting of a managed server as KEY=VALUE, checked as the
/// `liveness` table's key of that name is.
pub(crate) fn parse_liveness_setting(text: &str) -> Result<(String, String), String> {
    let (key, value) = text
        .split_once('=')
        .ok_or_else(|| format!("{text:?} is not KEY=VALUE, for example path=/healthz"))?;
    let (key, value) = (key.trim(), value.trim());

    match key {
        "path" => {
            if !value.starts_with('/') {
                return Err(format!("path: {value:?} must start with /"));
            }
        }
        "interval" | "timeout" => {
            if muru_config::parse_duration(value)?.is_zero() {
                return Err(format!("{key} must be longer than nothing"));
            }
        }
        "failures" => {
            value
                .parse::<u32>()
                .ok()
                .filter(|count| *count > 0)
                .ok_or_else(|| format!("failures: {value:?} is not a count of at least 1"))?;
        }
        _ => {
            return Err(format!(
                "{key:?} is not a liveness setting: path, interval, timeout or failures"
            ));
        }
    }

    Ok((key.to_owned(), value.to_owned()))
}

/// The memory policy from --memory settings over a project table
/// (section 7.7), with the defaults of appendix C.
pub(crate) fn memory_policy(
    settings: &[(String, String)],
    table: Option<&muru_config::Memory>,
) -> anyhow::Result<muru_controller::model::MemoryPolicy> {
    let mut table = table.cloned().unwrap_or_default();

    for (key, value) in settings {
        match key.as_str() {
            "measure" => {
                table.measure = Some(
                    value
                        .parse()
                        .map_err(|e: muru_config::ParseError| anyhow::anyhow!("{e}"))?,
                )
            }
            "soft_limit" => table.soft_limit = Some(value.clone()),
            "soft_for" => table.soft_for = Some(value.clone()),
            "reclaim_first" => table.reclaim_first = Some(value == "true"),
            "hard_limit" => table.hard_limit = Some(value.clone()),
            "check_interval" => table.check_interval = Some(value.clone()),
            _ => {}
        }
    }

    let defaults = muru_controller::model::MemoryPolicy::default();
    let size = |text: &Option<String>, name: &str| -> anyhow::Result<Option<u64>> {
        text.as_ref()
            .map(|text| {
                muru_config::parse_size(text)
                    .map_err(|error| anyhow::anyhow!("memory.{name}: {error}"))
            })
            .transpose()
    };
    let duration = |text: &Option<String>, name: &str| -> anyhow::Result<Option<u64>> {
        text.as_ref()
            .map(|text| {
                muru_config::parse_duration(text)
                    .map(|duration| duration.as_millis() as u64)
                    .map_err(|error| anyhow::anyhow!("memory.{name}: {error}"))
            })
            .transpose()
    };
    let policy = muru_controller::model::MemoryPolicy {
        measure: table.measure.unwrap_or(defaults.measure),
        soft_limit: size(&table.soft_limit, "soft_limit")?,
        soft_for_ms: duration(&table.soft_for, "soft_for")?.unwrap_or(defaults.soft_for_ms),
        reclaim_first: table.reclaim_first.unwrap_or(defaults.reclaim_first),
        hard_limit: size(&table.hard_limit, "hard_limit")?,
        check_interval_ms: duration(&table.check_interval, "check_interval")?
            .unwrap_or(defaults.check_interval_ms),
    };

    if let (Some(soft), Some(hard)) = (policy.soft_limit, policy.hard_limit) {
        anyhow::ensure!(
            hard >= soft,
            "memory.hard_limit must not be below memory.soft_limit"
        );
    }

    anyhow::ensure!(
        policy.check_interval_ms > 0,
        "memory.check_interval must be longer than nothing"
    );
    Ok(policy)
}

/// The host's timeouts (section 7.6), resolved from --timeout and a
/// project table.
pub(crate) struct HostTimeouts {
    /// How long a request may run before it is interrupted; off when absent.
    pub soft: Option<Duration>,
    /// How long a request may run before its worker is replaced; off
    /// when absent.
    pub hard: Option<Duration>,
    /// The grace for a replaced worker's other requests.
    pub hard_drain_grace: Duration,
    /// The time before a stopping worker is killed, from when its
    /// WebSockets are closed.
    pub shutdown: Duration,
    /// How long a stopping worker keeps its open WebSockets.
    pub websocket_drain_grace: Duration,
    /// How long a stopping worker has for its shutdown work.
    pub exit_grace: Duration,
    /// How long an ASGI worker's event loop may stall.
    pub loop_stall: Duration,
    /// How long a worker may run no Python, or send no report.
    pub gil_stall: Duration,
    /// How long a worker may take from its fork to its first report.
    pub start: Duration,
}

/// How long a request may wait for one of a group's workers (section
/// 4.6), when its `timeouts` table says: the one limit on a request that
/// is a group's.
fn group_queue_timeout(group: &muru_config::Group) -> Result<Option<Duration>, String> {
    let timeouts = muru_config::RequestTimeouts {
        queue_timeout: group
            .timeouts
            .as_ref()
            .and_then(|timeouts| timeouts.queue_timeout.clone()),
        ..Default::default()
    };

    muru_config::check_request_limits(None, Some(&timeouts), None)
        .map(|settings| settings.queue_timeout)
}

/// The limits a table sets on the requests it serves (section 4.6), as
/// the edge takes them.
fn served_limits(settings: &muru_config::RequestLimitSettings) -> muru_edge::RequestLimits {
    muru_edge::RequestLimits {
        max_body_size: settings.max_body_size,
        queue_timeout: settings.queue_timeout,
        request_deadline: settings.request_deadline,
        body_idle_timeout: settings.body_idle_timeout,
        response_idle_timeout: settings.response_idle_timeout,
        websocket_max_message_size: settings.websocket_max_message_size,
    }
}

/// The host's timeouts from --timeout and a project table (section 7.6).
pub(crate) fn worker_timeouts(
    timeouts: &[(String, Duration)],
    table: Option<&muru_config::Timeouts>,
) -> anyhow::Result<HostTimeouts> {
    let parse = |text: &Option<String>, name: &str| -> anyhow::Result<Option<Duration>> {
        match text {
            Some(text) => muru_config::parse_duration(text)
                .map(Some)
                .map_err(|error| anyhow::anyhow!("[tool.muru.timeouts] {name}: {error}")),
            None => Ok(None),
        }
    };
    let mut soft = table.map_or(Ok(None), |table| parse(&table.soft_timeout, "soft_timeout"))?;
    let mut hard = table.map_or(Ok(None), |table| parse(&table.hard_timeout, "hard_timeout"))?;
    let mut grace = table
        .map_or(Ok(None), |table| {
            parse(&table.hard_drain_grace, "hard_drain_grace")
        })?
        .unwrap_or(Duration::from_secs(10));
    let mut shutdown = table
        .map_or(Ok(None), |table| {
            parse(&table.shutdown_timeout, "shutdown_timeout")
        })?
        .unwrap_or(Duration::from_secs(5));
    let mut websocket_drain_grace = table
        .map_or(Ok(None), |table| {
            parse(&table.websocket_drain_grace, "websocket_drain_grace")
        })?
        .unwrap_or_default();
    let mut exit_grace = table
        .map_or(Ok(None), |table| parse(&table.exit_grace, "exit_grace"))?
        .unwrap_or(Duration::from_secs(2));
    let mut loop_stall = table
        .map_or(Ok(None), |table| {
            parse(&table.loop_stall_timeout, "loop_stall_timeout")
        })?
        .unwrap_or(Duration::from_secs(10));
    let mut gil_stall = table
        .map_or(Ok(None), |table| {
            parse(&table.gil_stall_timeout, "gil_stall_timeout")
        })?
        .unwrap_or(Duration::from_secs(30));
    let mut start = table
        .map_or(Ok(None), |table| {
            parse(&table.start_timeout, "start_timeout")
        })?
        .unwrap_or(Duration::from_secs(120));

    for (name, duration) in timeouts {
        match name.as_str() {
            "soft" => soft = Some(*duration),
            "hard" => hard = Some(*duration),
            "hard_drain_grace" => grace = *duration,
            "shutdown" => shutdown = *duration,
            "websocket_drain_grace" => websocket_drain_grace = *duration,
            "exit_grace" => exit_grace = *duration,
            "loop_stall" => loop_stall = *duration,
            "gil_stall" => gil_stall = *duration,
            "start" => start = *duration,
            _ => {}
        }
    }

    // Section 7.6: the hard timeout backs the soft one up, so it must
    // come later.

    anyhow::ensure!(
        soft != Some(Duration::ZERO),
        "soft_timeout must be longer than nothing"
    );
    anyhow::ensure!(
        loop_stall > Duration::ZERO,
        "loop_stall_timeout must be longer than nothing"
    );
    anyhow::ensure!(
        gil_stall > Duration::ZERO,
        "gil_stall_timeout must be longer than nothing"
    );
    anyhow::ensure!(
        start >= Duration::from_secs(1),
        "start_timeout must be at least 1s"
    );

    if let (Some(soft), Some(hard)) = (soft, hard) {
        anyhow::ensure!(
            hard >= soft + Duration::from_secs(5),
            "hard_timeout must exceed soft_timeout by at least 5s"
        );
    }

    Ok(HostTimeouts {
        soft,
        hard,
        hard_drain_grace: grace,
        shutdown,
        websocket_drain_grace,
        exit_grace,
        loop_stall,
        gil_stall,
        start,
    })
}

/// Section 7.1: a worker group's timeouts, its own table over the
/// release's, with the release's stop budget.
fn group_timeouts(
    name: &str,
    table: Option<&muru_config::Timeouts>,
    release: &HostTimeouts,
) -> anyhow::Result<muru_controller::model::WorkerTimeouts> {
    muru_config::check_group_timeouts(table)
        .map_err(|error| anyhow::anyhow!("[tool.muru.groups.{name}] {error}"))?;
    let parse = |text: &Option<String>, key: &str| -> anyhow::Result<Option<u64>> {
        text.as_ref()
            .map(|text| {
                muru_config::parse_duration(text)
                    .map(|duration| duration.as_millis() as u64)
                    .map_err(|error| {
                        anyhow::anyhow!("[tool.muru.groups.{name}.timeouts] {key}: {error}")
                    })
            })
            .transpose()
    };
    let own = table.cloned().unwrap_or_default();
    let own = muru_controller::model::GroupTimeouts {
        soft_timeout_ms: parse(&own.soft_timeout, "soft_timeout")?,
        hard_timeout_ms: parse(&own.hard_timeout, "hard_timeout")?,
        hard_drain_grace_ms: parse(&own.hard_drain_grace, "hard_drain_grace")?,
        loop_stall_timeout_ms: parse(&own.loop_stall_timeout, "loop_stall_timeout")?,
        gil_stall_timeout_ms: parse(&own.gil_stall_timeout, "gil_stall_timeout")?,
        start_timeout_ms: parse(&own.start_timeout, "start_timeout")?,
    };
    let ms = |duration: Duration| duration.as_millis() as u64;
    let resolved = own.resolve(&muru_controller::model::WorkerTimeouts {
        soft_timeout_ms: release.soft.map(ms),
        hard_timeout_ms: release.hard.map(ms),
        hard_drain_grace_ms: ms(release.hard_drain_grace),
        shutdown_timeout_ms: ms(release.shutdown),
        websocket_drain_grace_ms: ms(release.websocket_drain_grace),
        exit_grace_ms: ms(release.exit_grace),
        loop_stall_timeout_ms: ms(release.loop_stall),
        gil_stall_timeout_ms: ms(release.gil_stall),
        start_timeout_ms: ms(release.start),
    });
    muru_controller::config::check_timeouts(&resolved)
        .map_err(|error| anyhow::anyhow!("[tool.muru.groups.{name}] {error}"))?;
    Ok(resolved)
}

/// Section 7.1: a worker group's memory policy, its own table over the
/// release's policy.
fn group_memory(
    name: &str,
    table: Option<&muru_config::Memory>,
    release: &muru_controller::model::MemoryPolicy,
) -> anyhow::Result<muru_controller::model::MemoryPolicy> {
    match table {
        Some(table) => release
            .with_table(table)
            .map_err(|error| anyhow::anyhow!("[tool.muru.groups.{name}] {error}")),
        None => Ok(release.clone()),
    }
}

/// What set each cap on what the application may ask for a request, in
/// the caps' order, where something other than an option did.
pub(crate) type CapSources = [Option<String>; muru_controller::caps::COUNT];

/// The caps on what the application may ask for a request (section
/// 4.6, ADR 0110), with where each was raised or lowered from the
/// built-in cap: `[run.limits]` in muru.local.toml, and over it
/// `--max-body-size` and the four request timeouts of `--timeout`,
/// which under `muructl serve` carry the serve file's `[serve.limits]`
/// and the variables too, each then named by the layer serve says set
/// it (issue 1262).
pub(crate) fn request_caps(
    args: &RunArgs,
    resolved: &Resolved,
) -> (muru_edge::RequestValues, CapSources) {
    let mut caps = muru_edge::RequestValues::CAPS;
    let mut from: [Option<&str>; muru_controller::caps::COUNT] =
        [None; muru_controller::caps::COUNT];
    let local = &resolved.serving.caps;

    if let Some(size) = local.max_body_size {
        caps.max_body_size = size;
        from[0] = Some("[run.limits]");
    }

    for (index, value, field) in [
        (1, local.queue_timeout, &mut caps.queue_timeout),
        (2, local.request_deadline, &mut caps.request_deadline),
        (3, local.body_idle_timeout, &mut caps.body_idle_timeout),
        (
            4,
            local.response_idle_timeout,
            &mut caps.response_idle_timeout,
        ),
    ] {
        if let Some(duration) = value {
            *field = duration;
            from[index] = Some("[run.limits]");
        }
    }

    if let Some(size) = local.websocket_max_message_size {
        caps.websocket_max_message_size = size;
        from[5] = Some("[run.limits]");
    }

    if let Some(size) = args.max_body_size {
        caps.max_body_size = size;
        from[0] = Some("--max-body-size");
    }

    if let Some(size) = args.websocket_max_message_size {
        caps.websocket_max_message_size = size;
        from[5] = Some("--websocket-max-message-size");
    }

    for (name, duration) in &args.timeouts {
        let (index, field) = match name.as_str() {
            "queue" => (1, &mut caps.queue_timeout),
            "deadline" => (2, &mut caps.request_deadline),
            "body_idle" => (3, &mut caps.body_idle_timeout),
            "response_idle" => (4, &mut caps.response_idle_timeout),
            _ => continue,
        };

        *field = *duration;
        from[index] = Some("--timeout");
    }

    // A cap an option carries for another of serve's layers is named
    // by that layer.

    let mut named = CapSources::default();

    for (index, option) in from.into_iter().enumerate() {
        named[index] = option.map(|option| {
            args.cap_sources[index]
                .clone()
                .unwrap_or_else(|| option.to_owned())
        });
    }

    (caps, named)
}

/// The directories a run or a serve writes to, whose file systems its
/// status gives (issue 1258): its run directory, a development run's
/// files in the user state location, the upload spool and the
/// application's data directory, with the media and uploads parts
/// where they are outside it.
pub(crate) fn status_dirs(
    run_dir: &Path,
    state: Option<&Path>,
    spool: &Path,
    data: Option<&muru_config::places::DataDirs>,
) -> Vec<muru_controller::filesystems::Dir> {
    use muru_controller::filesystems::{Dir, data_dirs};

    let mut dirs = vec![Dir::new("run", run_dir)];
    dirs.extend(state.map(|state| Dir::new("state", state)));
    dirs.push(Dir::new("spool", spool));
    dirs.extend(data.into_iter().flat_map(|data| data_dirs(data, None)));
    dirs
}

/// The caps as a run's or a serve's status gives them (issue 1255),
/// each with what set it: `[run.limits]` or the option for a run; for a
/// serve the option, the variable, or the table of the serve file or
/// the project that did (issue 1262); and built-in where nothing did.
pub(crate) fn status_caps(
    args: &RunArgs,
    resolved: &Resolved,
) -> Vec<muru_proto::admin::v1::RequestCap> {
    use muru_controller::caps;

    let (node, from) = request_caps(args, resolved);
    let from = from.map(|from| from.unwrap_or_else(|| caps::BUILT_IN.to_owned()));

    caps::node_caps(&caps::values(&node), &from)
}

/// How a run or a serve raises each of the five caps, as a message
/// that says a request was lowered names it.
pub(crate) fn cap_options(serve: bool) -> [String; muru_controller::caps::COUNT] {
    let options = [
        "--max-body-size",
        "--timeout queue=",
        "--timeout deadline=",
        "--timeout body_idle=",
        "--timeout response_idle=",
        "--websocket-max-message-size",
    ];
    let keys = [
        "max_body_size",
        "queue_timeout",
        "request_deadline",
        "body_idle_timeout",
        "response_idle_timeout",
        "websocket_max_message_size",
    ];

    let table = if serve {
        "[serve.limits] of the serve file"
    } else {
        "[run.limits] of muru.local.toml"
    };

    std::array::from_fn(|index| {
        format!(
            "raise it with {}, or {} in {table}",
            options[index], keys[index]
        )
    })
}

/// What the project asks for a request that the run's or the serve's
/// caps lower (section 4.6), one line each, for the start to report.
pub(crate) fn lowered_requests(args: &RunArgs, resolved: &Resolved, serve: bool) -> Vec<String> {
    use muru_controller::caps;

    let (node, _) = request_caps(args, resolved);
    let mut asks = vec![caps::Ask {
        who: "the project".to_owned(),
        asked: caps::stated(&muru_controller::model::ServedLimits::from_settings(
            &resolved.served,
        )),
    }];

    asks.extend(
        muru_controller::requests::limits_of(&resolved.request_rules)
            .into_iter()
            .map(|(who, limits)| caps::Ask {
                who,
                asked: caps::stated(&limits),
            }),
    );
    asks.extend(resolved.groups.iter().filter_map(|(name, group)| {
        let queue = group_queue_timeout(group).ok().flatten()?;

        Some(caps::Ask {
            who: format!("group {name}"),
            asked: [None, Some(queue.as_millis() as u64), None, None, None, None],
        })
    }));

    caps::lowered(
        &asks,
        &[caps::Context {
            node_names: cap_options(serve),
            ..caps::Context::node(&node, "")
        }],
    )
}

/// The run's limits (section 4.6): the caps of its options and
/// `[run.limits]` on what the application may ask, and the values of
/// the limits that are the operator's alone. What the project asks goes
/// to the edge with its release.
fn limits(args: &RunArgs, resolved: &Resolved, serve: bool) -> muru_edge::Limits {
    let mut defaults = muru_edge::Limits::default();

    if serve {
        defaults.max_queued_requests = muru_edge::queue::MAX_QUEUED_REQUESTS_SERVED;
    }

    let (caps, _) = request_caps(args, resolved);
    let mut limits = muru_edge::Limits {
        caps_are_options: true,
        max_connections: args.max_connections.unwrap_or(defaults.max_connections),
        max_connections_per_client: args
            .max_connections_per_client
            .unwrap_or(defaults.max_connections_per_client),
        max_queued_requests: args
            .max_queued_requests
            .unwrap_or(defaults.max_queued_requests),
        max_requests_per_connection: args
            .max_requests_per_connection
            .unwrap_or(defaults.max_requests_per_connection),
        ..defaults
    }
    .with_caps(caps);
    apply_timeouts(&mut limits, &args.timeouts);
    limits
}

/// Which entries of the access log's lists the project's own table has,
/// which name the project's request filters and Muru's alone (section
/// 11.2). The others are of whoever runs the application, and name
/// filters of every level.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ProjectLists {
    /// The list of the requests to write is the project's.
    pub include: bool,
    /// How many of the entries to leave out are, the first ones.
    pub exclude: usize,
}

impl ProjectLists {
    /// The two lists with what each entry may name. A `path:` entry of
    /// either is compared with the path the application sees.
    fn listed(self, include: &[String], exclude: &[String]) -> [Vec<Listed>; 2] {
        let entries = |texts: &[String], project: bool| {
            let reach = if project {
                Reach::Project
            } else {
                Reach::Every
            };
            muru_edge::access::listed(texts, reach, PathOf::Application)
        };
        let (own, others) = exclude.split_at(self.exclude.min(exclude.len()));

        [
            entries(include, self.include),
            [entries(own, true), entries(others, false)].concat(),
        ]
    }
}

/// The access log of a server of one application: the request filters
/// that say which requests are written and which are left out, `project`
/// saying which entries are the project's, to the terminal or as JSON
/// lines to the file.
fn access_log_config(
    include: &[String],
    exclude: &[String],
    project: ProjectLists,
    file: Option<&Path>,
    query: muru_edge::access::Query,
    request_cpu: bool,
) -> anyhow::Result<muru_edge::access::Config> {
    use muru_edge::access::{Config, Destination, Node};

    // A table's lists were checked when it was read, so what is wrong here
    // was given as an option.

    muru_config::check_access_log(Some(include), exclude).map_err(|error| {
        anyhow::anyhow!(
            "--{}",
            error
                .replacen("access_log_exclude", "access-log-exclude", 1)
                .replacen("access_log", "access-log", 1)
        )
    })?;

    let [listed_include, listed_exclude] = project.listed(include, exclude);

    // A log that is to write nothing opens no file.

    let destination = match file {
        _ if include == ["none"] => Destination::Off,
        Some(path) => Destination::File(path.to_path_buf()),
        None => Destination::Terminal,
    };

    Ok(Config {
        destination,
        node: Node {
            include: listed_include,
            exclude: listed_exclude,
            query,
            no_request_cpu: !request_cpu,
            ..Node::default()
        },
    })
}

/// How `muructl run` serves (section 13.1), once the flags, muru.local.toml,
/// the project's run table and the defaults are merged: a flag wins, then
/// the local file, then the table; lists add across the layers.
struct Serving {
    port: Option<Port>,
    https: bool,
    https_only: bool,
    https_port: Option<Port>,
    /// A certificate and key to serve, relative to the project.
    tls_cert: Option<PathBuf>,
    tls_key: Option<PathBuf>,
    /// Names the development certificate covers besides localhost.
    hosts: Vec<String>,
    /// A .env file, relative to the project, the run starts with.
    env_file: Option<PathBuf>,
    /// Whether the run reloads on changes.
    reload: bool,
    /// Which of the project's services run beside the application.
    services: run_services::Choice,
    reload_dirs: Vec<PathBuf>,
    reload_include: Vec<String>,
    reload_exclude: Vec<String>,
    /// The request filters whose requests the access log writes.
    access_log: Vec<String>,
    /// The file the access log goes to in place of the terminal,
    /// relative to the project.
    access_log_file: Option<PathBuf>,
    /// The request filters whose requests it leaves out.
    access_log_exclude: Vec<String>,
    /// Which entries of the two lists are the project's.
    project_lists: ProjectLists,
    /// What the access log keeps of the query string.
    access_log_query: muru_edge::access::Query,
    /// The dashboard's address, off, or none for the default.
    dashboard: Option<String>,
    compression: bool,
    /// Whether the CPU time of requests is measured.
    request_cpu: bool,
    /// Whether the edge inserts the toolbar into HTML pages, in
    /// development mode only.
    toolbar: bool,
    /// Whether every line on the terminal carries the full time.
    timestamps: bool,
    /// The muru.local.toml read, when there was one.
    local: Option<PathBuf>,
    /// The application's data directory, when one is named (issue 849).
    data_dir: Option<PathBuf>,
    /// The caps of `[run.limits]` in muru.local.toml on what the
    /// application may ask for a request (section 4.6).
    caps: muru_config::RequestLimitSettings,
    /// Whether the application's processes start from a clean
    /// environment, and what is let through to one (issue 1052).
    start: clean_env::Start,
    /// The tunnel table (section 13.17), which --tunnel alone acts on.
    tunnel: muru_config::RunTunnel,
}

impl Serving {
    /// Section 13.12: what a detour leaves of the settings. It has no
    /// listener, certificate or hosts of its own, and the daemon's edge
    /// compresses, so those keys are set aside whatever set them.
    fn for_detour(&mut self) {
        self.port = None;
        self.https = false;
        self.https_only = false;
        self.https_port = None;
        self.tls_cert = None;
        self.tls_key = None;
        self.hosts.clear();
        self.compression = false;
    }

    /// Lay the flags over `settings`, the local file and the table
    /// already layered. Reload is on by default in development mode and
    /// off under --public, where only the flag turns it on.
    fn resolve(
        args: &RunArgs,
        settings: &muru_config::RunSettings,
        local: Option<PathBuf>,
    ) -> anyhow::Result<Self> {
        let port = |flag: Option<Port>, key: &Option<muru_config::RunPort>| {
            flag.or_else(|| {
                key.as_ref().map(|port| match port {
                    muru_config::RunPort::Number(number) => Port::Number(*number),
                    muru_config::RunPort::Named(_) => Port::Auto,
                })
            })
        };
        let strings = |under: &[String], over: &[String]| -> Vec<String> {
            under.iter().chain(over).cloned().collect()
        };

        let services = if args.no_services {
            run_services::Choice::None
        } else if !args.services.is_empty() {
            run_services::Choice::parse(&args.services)
        } else if settings.services == Some(false) {
            run_services::Choice::None
        } else {
            run_services::Choice::All
        };

        let reload = if args.no_reload {
            false
        } else if args.reload {
            true
        } else if args.public {
            false
        } else {
            settings.reload.unwrap_or(true)
        };

        let access_log = match (&args.access_log, &settings.access_log) {
            (Some(given), _) => admin::chosen("--access-log", given)?,
            (None, Some(names)) => names.list().to_vec(),
            (None, None) => vec!["all".to_owned()],
        };

        let query = args
            .access_log_query
            .as_deref()
            .or(settings.access_log_query.as_deref())
            .unwrap_or("keep");
        let access_log_query = muru_edge::access::Query::parse(query).ok_or_else(|| {
            anyhow::anyhow!("--access-log-query {query:?} is not keep, mask or drop")
        })?;

        // A certificate of the store holds both files, so a key is not
        // given with it, and one the settings give is for their own
        // certificate and not the flag's.

        let tls_cert = args
            .tls_cert
            .clone()
            .or_else(|| settings.tls_cert.as_deref().map(PathBuf::from));
        let entry = tls_cert.as_deref().and_then(store_certificate);

        let tls_key = match (&args.tls_cert, entry) {
            (Some(_), Some(_)) => args.tls_key.clone(),
            _ => args
                .tls_key
                .clone()
                .or_else(|| settings.tls_key.as_deref().map(PathBuf::from)),
        };

        match (&tls_cert, &tls_key, entry) {
            (Some(certificate), Some(_), Some(_)) => anyhow::bail!(
                "--tls-key is not given with --tls-cert {}, which holds both files",
                certificate.display()
            ),
            (Some(_), None, None) => anyhow::bail!(
                "--tls-cert needs --tls-key, unless it names a certificate of the store as \
                 certs:NAME"
            ),
            _ => {}
        }

        Ok(Self {
            port: port(args.port, &settings.port),
            https: !args.no_https && (args.https || settings.https == Some(true)),
            https_only: !args.no_https_only
                && (args.https_only || settings.https_only == Some(true)),
            https_port: port(args.https_port, &settings.https_port),
            tls_cert,
            tls_key,
            hosts: strings(&settings.hosts, &args.hosts),
            env_file: args
                .env_file
                .clone()
                .or_else(|| settings.env_file.as_deref().map(PathBuf::from)),
            reload,
            services,
            reload_dirs: settings
                .reload_dirs
                .iter()
                .map(PathBuf::from)
                .chain(args.reload_dir.iter().cloned())
                .collect(),
            reload_include: strings(&settings.reload_include, &args.reload_include),
            reload_exclude: strings(&settings.reload_exclude, &args.reload_exclude),
            access_log,
            access_log_file: args
                .access_log_file
                .clone()
                .or_else(|| settings.access_log_file.as_deref().map(PathBuf::from)),
            access_log_exclude: strings(
                &settings.access_log_exclude,
                &admin::entries(&args.access_log_exclude),
            ),
            project_lists: args.project_lists,
            access_log_query,
            dashboard: args
                .dashboard
                .clone()
                .or_else(|| settings.dashboard.clone()),
            compression: !args.no_compression && settings.compression != Some(false),
            request_cpu: !args.no_request_cpu && settings.request_cpu != Some(false),
            toolbar: !args.public
                && !args.no_toolbar
                && (args.toolbar || settings.toolbar == Some(true)),
            timestamps: !args.no_timestamps
                && (args.timestamps || settings.timestamps == Some(true)),
            local,
            data_dir: args
                .data_dir
                .clone()
                .or_else(|| settings.data_dir.as_deref().map(PathBuf::from)),
            caps: muru_config::check_request_caps(settings.limits.as_ref())
                .map_err(|error| anyhow::anyhow!("[run] {error}"))?,
            start: clean_env::Start {
                clean: !args.no_clean_env && (args.clean_env || settings.clean_env == Some(true)),
                pass: strings(&settings.pass_env, &args.pass_env),
                serve: false,
            }
            .checked()?,
            tunnel: settings.tunnel.clone().unwrap_or_default(),
        })
    }

    /// Whether TLS is served at all.
    fn tls(&self) -> bool {
        self.https || self.https_only || self.tls_cert.is_some()
    }
}

/// What `muructl run` runs once the command line and the project's
/// [tool.muru] table are merged: a flag wins, then the table, then the
/// defaults of section 13.1.
struct Resolved {
    entrypoint: String,
    interface: muru_config::Interface,
    factory: Option<muru_config::FactoryPhase>,
    /// Whether gRPC server reflection is served (section 6.13).
    reflection: bool,
    /// The interface the default mount's requests may be handed to
    /// (section 6.14).
    handoff: Option<muru_config::Handoff>,
    /// The origins whose pages may call it through gRPC-Web.
    grpc_web_origins: Vec<String>,
    processes: usize,
    threads: usize,
    sync_threads: usize,
    /// The event loop ASGI and gRPC applications run on (section 6.6).
    event_loop: muru_config::EventLoop,
    concurrency: usize,
    /// How many requests may wait for a worker in each group (section
    /// 4.18); 0 for no limit but the run's.
    max_queued_requests: usize,
    preload: muru_config::Preload,
    hooks: Option<String>,
    /// The modules the host imports after the entrypoint and the mounts
    /// (section 6.1).
    preload_modules: Vec<String>,
    /// The instrumentation modules (section 6.15): muru.local.toml's,
    /// then the table's.
    instrumentation: Vec<muru_config::Instrumentation>,
    /// `tracing` (section 11.6) as written: a flag's, else
    /// muru.local.toml's, else a run table's, else the table's.
    tracing: Option<muru_config::Tracing>,
    /// The muru.local.toml `tracing` came from, when it came from one.
    tracing_from_local: Option<PathBuf>,
    /// The table's `tracing_middleware` key, for the entrypoint.
    tracing_middleware: Option<bool>,
    /// The instrumentation entry that sets tracing up, when it is on;
    /// the host is given it ahead of the listed modules.
    tracing_entry: Option<muru_config::Instrumentation>,
    /// `lazy_imports` (section 6.17) as written: muru.local.toml's, else
    /// the table's.
    lazy_imports: Option<bool>,
    /// The muru.local.toml `lazy_imports` came from, when it came from one.
    lazy_imports_from_local: Option<PathBuf>,
    /// `import_report` (section 6.18) as written: a flag's, else
    /// muru.local.toml's, else a run table's, else the table's.
    import_report: Option<bool>,
    /// The muru.local.toml `import_report` came from, when it came from one.
    import_report_from_local: Option<PathBuf>,
    /// The directory the host runs in.
    project: PathBuf,
    /// The file the table came from, when there was one.
    source: Option<PathBuf>,
    /// The table's `python` key: a path or a request (section 8.1).
    python: Option<String>,
    /// The table's build settings (section 8.2).
    build: Option<muru_config::Build>,
    /// The build mode muru.local.toml sets for this machine.
    local_build_when: Option<muru_config::BuildWhen>,
    /// Named worker groups from the table (section 7.1).
    groups: std::collections::BTreeMap<String, muru_config::Group>,
    /// The release's scaling policy from the table, which `muructl
    /// serve` applies (sections 7.4 and 13.9).
    scaling: Option<muru_config::Scaling>,
    /// Named mounts from the table (section 6.7).
    mounts: std::collections::BTreeMap<String, muru_config::Mount>,
    /// Logging defaults from the table (section 11.4).
    logging: Option<muru_config::Logging>,
    /// The GIL switch interval, in microseconds (section 6.4).
    switch_interval_us: Option<u64>,
    /// Requests a worker serves before it is replaced (section 7.7).
    max_requests: Option<u64>,
    /// How long a worker lives before it is replaced (section 7.7).
    max_lifetime: Option<Duration>,
    /// How many workers a group may run over and under its count while
    /// workers are swapped (section 7.8).
    max_surge: u32,
    max_unavailable: u32,
    /// The host's timeouts from the table (section 7.6).
    timeouts: Option<muru_config::Timeouts>,
    /// The table's own limits on a request (section 4.6): its
    /// `max_body_size` and the request timeouts of its `timeouts`.
    served: muru_config::RequestLimitSettings,
    /// The table's rules for some of its requests (section 4.6), as the
    /// edge takes them.
    requests: Vec<muru_proto::edge::v1::RequestRule>,
    /// The table's rewrite rules (section 4.23), as the edge takes them
    /// and as the table has them.
    rewrite: Vec<muru_proto::edge::v1::RewriteRule>,
    rewrite_rules: Vec<muru_config::RewriteRule>,
    /// The same rules as the table has them, for `--print-config`.
    request_rules: Vec<muru_config::RequestRule>,
    /// Section 4.10: the default mount's redirect settings from the table.
    accel_redirect: bool,
    cgi_local_redirect: bool,
    /// Section 4.9: the default mount's file hints by path from the table.
    sendfile_roots: Vec<String>,
    sendfile_header: Option<String>,
    /// Section 4.9: the application's own directories of files, the
    /// table's with the layers above laid over them by prefix, each with
    /// where it was written (ADR 0108).
    statics: statics::Laid,
    /// Section 4.14: the client classes that apply to the application,
    /// every level's laid over the ones below, with what was replaced
    /// and where each class that stands was written.
    classes: muru_controller::clients::Layered,
    /// Section 11.2: the request filters of every level.
    filters: run_filters::Levels,
    /// What the project's secrets are bound to (issue 1185), and the
    /// line a start says of each.
    secrets: Arc<secret_bindings::Bindings>,
    secret_lines: Vec<Result<String, String>>,
    /// What says that `${app:revision}` is empty, when a template names
    /// it and no commit is known (issue 1246).
    revision_unknown: Option<String>,
    /// The muru.local.toml, or under serve the serve file, whose
    /// instrumentation modules come before the project's.
    instrumentation_from_local: Option<PathBuf>,
    /// Section 4.12: the error pages and the override from the table.
    error_pages: std::collections::BTreeMap<String, muru_config::ErrorPage>,
    error_override: Option<muru_config::ErrorOverride>,
    /// The memory table (section 7.7).
    memory: Option<muru_config::Memory>,
    /// Environment variables from the table (section 10.8), with those of
    /// the run's `.env` file over them (section 13.1).
    env: std::collections::BTreeMap<String, muru_config::EnvValue>,
    /// The names the run's `.env` file sets, for --print-config.
    env_file_names: Vec<String>,
    /// How the run serves (section 13.1).
    serving: Serving,
    /// Where this way of running binds the project's named places and
    /// what it sets its vars to (issues 1030 and 1042), with where each
    /// was written.
    given: places::Given,
    /// The places the application is given (issues 849 and 850): its
    /// data directory and its directory of built static files.
    places: muru_controller::places::Places,
    /// The places and vars the project declares, for a listing of where
    /// each value came from (issue 1054).
    declared_places: std::collections::BTreeMap<String, muru_config::places::Declaration>,
    declared_vars: std::collections::BTreeMap<String, muru_config::vars::Declaration>,
    /// The tables as they were read, for --print-config.
    layers: print_config::Layers,
}

impl Resolved {
    /// These settings, read again for a reload, with what only a restart
    /// applies kept as `running` has it: the run table, the interpreter
    /// and the limits on a request (issue 783).
    /// The places and vars as `debug inspect` lists them for the run
    /// (issue 1054), each with the layer of the run that gave it.
    fn listing(&self) -> muru_controller::places::Listing {
        self.places.listing(&muru_controller::places::Given {
            declared_places: &self.declared_places,
            declared_vars: &self.declared_vars,
            bound: &self.given.places,
            set: &self.given.vars,
            shared: None,
        })
    }

    fn keeping_restart_only(mut self, mut running: Resolved) -> Resolved {
        std::mem::swap(&mut self.serving, &mut running.serving);
        std::mem::swap(&mut self.places, &mut running.places);

        // What the kept places were given from goes with them.

        std::mem::swap(&mut self.given, &mut running.given);
        std::mem::swap(&mut self.declared_places, &mut running.declared_places);
        std::mem::swap(&mut self.declared_vars, &mut running.declared_vars);
        std::mem::swap(&mut self.python, &mut running.python);
        std::mem::swap(&mut self.layers.run, &mut running.layers.run);
        std::mem::swap(&mut self.layers.local, &mut running.layers.local);
        self
    }

    /// The instrumentation modules the host is given (sections 6.15 and
    /// 11.6): tracing's own module first when tracing is on, so its
    /// request middleware is the outermost wrapper, then the listed ones.
    fn host_instrumentation(&self) -> Vec<muru_config::Instrumentation> {
        self.host_instrumentation_reporting(false)
    }

    /// The instrumentation modules the host is given, with the import
    /// report on whatever `import_report` says when `report` is set, as
    /// `muructl check --imports` asks (section 6.18). The module that
    /// defers imports and records the report comes first, ahead of
    /// tracing's, when either is on.
    fn host_instrumentation_reporting(&self, report: bool) -> Vec<muru_config::Instrumentation> {
        let workers = self.processes
            + self
                .groups
                .values()
                .map(|group| group.processes.unwrap_or(self.processes))
                .sum::<usize>();

        // Where lazy_imports was set, by its file's name, for the
        // report's advice (issue 786).

        let lazy_from = match (&self.lazy_imports_from_local, &self.source) {
            (Some(local), _) => local.file_name(),
            (None, Some(source)) if self.lazy_imports.is_some() => source.file_name(),
            _ => None,
        }
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();

        let lazy = muru_config::lazy_imports_entry(
            self.lazy_imports == Some(true),
            report || self.import_report == Some(true),
            workers,
            &lazy_from,
        );

        lazy.iter()
            .chain(&self.tracing_entry)
            .chain(&self.instrumentation)
            .cloned()
            .collect()
    }
}

/// Defaults for development runs (section 13.1): one worker with a few threads.
const DEFAULT_PROCESSES: usize = 1;
const DEFAULT_THREADS: usize = 4;
/// Defaults for ASGI workers (section 6.6): the sync pool and the loop's
/// concurrency, the latter the mount default of appendix C.
const DEFAULT_SYNC_THREADS: usize = 8;
const DEFAULT_CONCURRENCY: usize = 1000;

fn resolve(args: &RunArgs) -> anyhow::Result<Resolved> {
    resolve_for(args, None)
}

/// What a start says of the application's client classes (section 4.14,
/// issue 1172): a line for each definition a level above replaces, and
/// a warning for each class a group or a requests rule names that no
/// level defines.
fn class_report(resolved: &Resolved) -> Vec<String> {
    let groups: Vec<(String, Vec<String>)> = resolved
        .groups
        .iter()
        .map(|(name, group)| {
            (
                name.clone(),
                group
                    .matches
                    .as_ref()
                    .map(|matches| matches.client_class.clone())
                    .unwrap_or_default(),
            )
        })
        .collect();
    let mut lines = resolved.classes.replaced.clone();

    lines.extend(
        muru_controller::clients::undefined(&groups, &resolved.request_rules, &|class| {
            resolved.classes.names().any(|name| name == class)
        })
        .into_iter()
        .map(|line| format!("warning: {line}")),
    );
    lines
}

/// Every second, read the client classes' list files again when one has
/// changed and give the edge the rules (section 4.14).
fn watch_class_lists(
    policies: Arc<std::sync::Mutex<muru_controller::clients::ClientPolicies>>,
    classes: Arc<muru_edge::classify::Scoped>,
) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(1));

        loop {
            tick.tick().await;
            let mut policies = policies.lock().expect("classes poisoned");

            match policies.refresh() {
                Ok(changed) if changed.is_empty() => {}
                Ok(changed) => {
                    let names: Vec<String> = changed
                        .iter()
                        .map(|path| path.display().to_string())
                        .collect();

                    match classes.replace(&policies.classes_message) {
                        Ok(()) => {
                            muru_common::muru_println!("read {} again", names.join(", "));
                        }
                        Err(error) => muru_common::muru_println!(
                            "warning: {error}; the client classes stay as they were"
                        ),
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, "a client class list could not be read; the last one read stays");
                }
            }
        }
    });
}

/// Resolve the arguments for a development run, or with `serve` for
/// `muructl serve` (section 13.9), which reads neither the run table nor
/// muru.local.toml and has its own worker count when nothing sets one.
fn resolve_for(args: &RunArgs, serve: Option<&serve::Mode>) -> anyhow::Result<Resolved> {
    let chdir = args.chdir.clone();

    let (entrypoint, project) = match args.app.as_deref() {
        Some(app) if Path::new(app).is_dir() => {
            anyhow::ensure!(
                chdir.is_none(),
                "give the project as the argument or with --chdir, not both"
            );
            (None, PathBuf::from(app))
        }
        Some(app)
            if Path::new(app)
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| muru_config::PROJECT_FILES.contains(&name)) =>
        {
            let path = Path::new(app);
            anyhow::ensure!(path.is_file(), "{app} does not exist");
            anyhow::ensure!(
                chdir.is_none(),
                "give the project as the argument or with --chdir, not both"
            );
            (
                None,
                path.parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                    .map_or_else(|| PathBuf::from("."), Path::to_path_buf),
            )
        }
        Some(app) => {
            anyhow::ensure!(
                !app.contains('/') && !app.ends_with(".py"),
                "{app} is neither module:callable nor a project directory"
            );
            (
                Some(app.to_owned()),
                chdir.unwrap_or_else(|| PathBuf::from(".")),
            )
        }
        None => (None, chdir.unwrap_or_else(|| PathBuf::from("."))),
    };

    // Issue 1156: the project is absolute from here on, taken from the
    // directory the command runs in. The host, the build and the project's
    // commands run in the project, where the path as typed would name
    // another directory, and every path built from the project below is
    // absolute with it.

    let project = std::path::absolute(&project)
        .with_context(|| format!("finding the project {}", project.display()))?;

    let (source, table) = match muru_config::load_project(&project)? {
        Some((path, table)) => (Some(path), table),
        None => (None, muru_config::ToolMuru::default()),
    };

    // Section 13.1: how the run serves, from the flags over muru.local.toml
    // over the project's run table over the defaults. The table is
    // checked as the local file was when it was read.

    let run_table = if serve.is_some() {
        muru_config::RunSettings::default()
    } else {
        table.run.clone().unwrap_or_default()
    };
    run_table.check().map_err(|error| {
        anyhow::anyhow!(
            "{}: [run] {error}",
            source.as_deref().map_or_else(
                || "the project".to_owned(),
                |path| path.display().to_string()
            )
        )
    })?;

    let local_file = match serve {
        Some(_) => None,
        None => muru_config::load_local(&project, source.as_deref())?,
    };

    let local_names = local_file
        .as_ref()
        .map(|(_, file)| places::Tables {
            places: file.places.clone(),
            vars: file.vars.clone(),
        })
        .unwrap_or_default();

    let local_static = local_file
        .as_ref()
        .map(|(_, file)| file.static_dirs.clone())
        .unwrap_or_default();

    // Issue 1172: the classes of this machine's runs, tried before the
    // project's own, with their lists beside the file.

    let local_classes = local_file
        .as_ref()
        .filter(|(_, file)| !file.client_class.is_empty())
        .map(|(path, file)| muru_controller::clients::Level {
            classes: file.client_class.clone(),
            directory: path
                .parent()
                .map_or_else(|| PathBuf::from("."), Path::to_path_buf),
            definition: format!("the definition in {}", muru_config::LOCAL_FILE),
            by: muru_config::LOCAL_FILE.to_owned(),
        });

    // Section 11.2: and the request filters of this machine's runs.

    let local_filters = local_file
        .as_ref()
        .map(|(_, file)| file.request_filter.clone())
        .unwrap_or_default();

    // Issue 1185: what this machine's file binds the project's secrets
    // to, with the directory a relative file is taken from.

    let local_secrets = local_file.as_ref().map(|(path, file)| {
        (
            file.secrets.clone(),
            path.parent()
                .map_or_else(|| PathBuf::from("."), Path::to_path_buf),
        )
    });

    let (local, local_run, local_build_when, local_instrumentation, local_tracing, local_imports) =
        match local_file {
            Some((path, file)) => (
                Some(path),
                file.run,
                file.build_when,
                file.instrumentation,
                file.tracing,
                (file.lazy_imports, file.import_report),
            ),
            None => (
                None,
                muru_config::RunSettings::default(),
                None,
                Vec::new(),
                None,
                (None, None),
            ),
        };
    let (local_lazy, local_report) = local_imports;

    // ADR 0108: under muructl serve the serve file stands where
    // muru.local.toml does for a run, for the settings that take the
    // place of the project's where the application is loaded.

    let overlay = serve.and_then(|mode| mode.overlay.as_ref());

    let (over, local_instrumentation, local_tracing, local_lazy, local_report) = match overlay {
        Some(overlay) => (
            Some(overlay.path.clone()),
            overlay.instrumentation.clone(),
            overlay.tracing.clone(),
            overlay.lazy_imports,
            overlay.import_report,
        ),
        None => (
            local.clone(),
            local_instrumentation,
            local_tracing,
            local_lazy,
            local_report,
        ),
    };

    // Each of the three is named by the serve file that sets it, of the
    // two there may be.

    let (tracing_over, lazy_over, report_over) = match overlay {
        Some(overlay) => (
            overlay.tracing_from.clone(),
            overlay.lazy_imports_from.clone(),
            overlay.import_report_from.clone(),
        ),
        None => (over.clone(), over.clone(), over.clone()),
    };

    // Section 6.15: this machine's instrumentation modules come before the
    // project's, so a tool one developer adds measures the others too.

    let instrumentation: Vec<muru_config::Instrumentation> = local_instrumentation
        .into_iter()
        .chain(table.instrumentation.iter().cloned())
        .collect();
    muru_config::check_instrumentation(&instrumentation)
        .map_err(|error| anyhow::anyhow!("[tool.muru] {error}"))?;
    muru_config::check_preload_modules(&table.preload_modules)
        .map_err(|error| anyhow::anyhow!("[tool.muru] {error}"))?;

    // Section 11.6: tracing is set up by a module of Muru's own, at the
    // head of the list the host is given. The flags, then muru.local.toml's
    // tracing, then the run tables (muru.local.toml's over the project's)
    // take the place of the project's tracing, for runs alone.

    let tracing_flag = match (args.tracing, args.no_tracing) {
        (true, _) => Some(muru_config::Tracing::Enabled(true)),
        (_, true) => Some(muru_config::Tracing::Enabled(false)),
        _ => None,
    };

    let tracing_from_local = (tracing_flag.is_none() && local_tracing.is_some())
        .then_some(tracing_over)
        .flatten();
    let tracing = tracing_flag
        .or(local_tracing)
        .or_else(|| local_run.tracing.clone())
        .or_else(|| run_table.tracing.clone())
        .or_else(|| table.tracing.clone());

    let tracing_entry = muru_config::tracing_instrumentation(
        tracing.as_ref(),
        table.tracing_middleware,
        &table.mounts,
        &instrumentation,
    )
    .map_err(|error| anyhow::anyhow!("[tool.muru] {error}"))?;

    // Sections 6.17 and 6.18: deferral and the import report are set up
    // by a module of Muru's own too, at the very head of the list, so the
    // imports of the modules after it can be deferred and recorded.
    // muru.local.toml's lazy_imports and import_report take the place of
    // the project's. The import report, like tracing, is also a key of
    // the run tables and a flag (issue 1144), for runs alone: the flags,
    // then muru.local.toml's import_report, then the run tables
    // (muru.local.toml's over the project's), then the project's.

    let lazy_imports_from_local = local_lazy.is_some().then_some(lazy_over).flatten();
    let lazy_imports = local_lazy.or(table.lazy_imports);

    let import_report_flag = match (args.import_report, args.no_import_report) {
        (true, _) => Some(true),
        (_, true) => Some(false),
        _ => None,
    };

    let import_report_from_local = (import_report_flag.is_none() && local_report.is_some())
        .then_some(report_over)
        .flatten();
    let import_report = import_report_flag
        .or(local_report)
        .or(local_run.import_report)
        .or(run_table.import_report)
        .or(table.import_report);
    muru_config::lazy_imports_instrumentation(lazy_imports, import_report, 0, &instrumentation)
        .map_err(|error| anyhow::anyhow!("[tool.muru] {error}"))?;

    let layers = print_config::Layers::new(&table, &run_table, &local_run);
    let mut serving = Serving::resolve(args, &run_table.layered(&local_run), local)?;
    serving.start.serve = serve.is_some();

    // Section 11.2: a run's own table is the lowest layer of the access
    // log's lists. Serve has said the same of its layers.

    if serve.is_none() {
        serving.project_lists = ProjectLists {
            include: args.access_log.is_none()
                && local_run.access_log.is_none()
                && run_table.access_log.is_some(),
            exclude: run_table.access_log_exclude.len(),
        };
    }

    // Section 13.1: the run's .env file, named explicitly, over what the
    // project's table declares. The file is read once, as the run starts.

    let mut env = table.env.clone();
    let mut env_file_names = Vec::new();

    // Issue 1185: what each secret the project names is bound to, the
    // options over this machine's file under a run and serve's layers
    // under serve, with the run's .env file among the variables an
    // unbound secret is looked for in.

    let mut secrets = match serve {
        Some(mode) => mode.secrets.clone(),
        None => {
            let mut secrets =
                secret_bindings::Bindings::new(&format!("{} [secrets]", muru_config::LOCAL_FILE));
            secrets.options(&args.secrets).map_err(anyhow::Error::msg)?;

            if let Some((bindings, directory)) = &local_secrets {
                secrets.layer(bindings, directory, muru_config::LOCAL_FILE);
            }

            secrets
        }
    };

    if let Some(file) = &serving.env_file {
        let variables = read_env_file(&project.join(file))?;
        secrets.with_environment(&variables);

        for (name, value) in variables {
            if !env_file_names.contains(&name) {
                env_file_names.push(name.clone());
            }

            env.insert(name, muru_config::EnvValue::Plain(value));
        }
    }

    // Whether the entrypoint is a factory belongs to the entrypoint: the
    // table's factory settings apply to the table's entrypoint only.

    let from_table = entrypoint.is_none();

    let entrypoint = match entrypoint.or_else(|| table.entrypoint.clone()) {
        Some(entrypoint) => entrypoint,
        None => match &source {
            Some(path) => anyhow::bail!(
                "{} has no entrypoint in its [tool.muru] table; give one as module:callable",
                path.display()
            ),
            None => anyhow::bail!(
                "no entrypoint: give module:callable, or a project directory with a [tool.muru] table in its pyproject.toml or muru.toml"
            ),
        },
    };

    let factory = if args.factory || (from_table && table.factory == Some(true)) {
        Some(
            table
                .factory_phase
                .filter(|_| from_table)
                .unwrap_or(muru_config::FactoryPhase::Worker),
        )
    } else {
        None
    };
    muru_config::check_origins(&table.grpc_web_origins).map_err(|error| anyhow::anyhow!(error))?;

    // The project's groups, mounts, scaling and variables are checked as
    // the daemon checks them, so a project that runs here deploys.

    muru_controller::config::check_groups_and_mounts(&table.groups, &table.mounts)
        .map_err(|error| anyhow::anyhow!("[tool.muru] {error}"))?;
    let processes = args
        .processes
        .or(table.processes)
        .unwrap_or(DEFAULT_PROCESSES);
    muru_controller::config::check_scaling(table.scaling.as_ref(), &table.groups, processes as u32)
        .map_err(|error| anyhow::anyhow!("[tool.muru] {error}"))?;

    for name in table.env.keys() {
        muru_config::check_env_name(name)
            .map_err(|error| anyhow::anyhow!("[tool.muru] {error}"))?;
    }

    let max_requests = args.max_requests.or(table.max_requests);
    anyhow::ensure!(
        max_requests != Some(0),
        "[tool.muru] max_requests must be at least 1"
    );

    // Section 7.8: the swap settings, which must leave a way to swap.

    let max_surge = args
        .max_surge
        .or(table.max_surge)
        .unwrap_or(muru_config::DEFAULT_MAX_SURGE);
    let max_unavailable = args
        .max_unavailable
        .or(table.max_unavailable)
        .unwrap_or(muru_config::DEFAULT_MAX_UNAVAILABLE);
    muru_config::check_swap(max_surge, max_unavailable)
        .map_err(|error| anyhow::anyhow!("[tool.muru] {error}"))?;

    // Section 4.9: the file hint keys, the release's and each mount's
    // over them.

    let release_source = project.clone();
    muru_config::check_release_sendfile(
        &table.sendfile_roots,
        table.sendfile_header.as_deref(),
        &release_source,
    )
    .map_err(|error| anyhow::anyhow!("[tool.muru] {error}"))?;

    for (name, mount) in &table.mounts {
        let roots = mount
            .sendfile_roots
            .as_ref()
            .unwrap_or(&table.sendfile_roots);
        let header = mount
            .sendfile_header
            .as_deref()
            .or(table.sendfile_header.as_deref());
        muru_config::check_release_sendfile(roots, header, &release_source)
            .map_err(|error| anyhow::anyhow!("[tool.muru] mount {name}: {error}"))?;
    }

    let interface = args
        .interface
        .or(table.interface)
        .unwrap_or(muru_config::Interface::Auto);
    muru_config::check_handoff(table.handoff, Some(interface))
        .map_err(|error| anyhow::anyhow!("[tool.muru] {error}"))?;

    // Section 4.9 and ADR 0108: the table's static directories, with
    // each layer above them laid by prefix, an entry in place of the one
    // with its prefix or added. A run lays muru.local.toml's entries and
    // then its options; serve lays what its own layers gave.

    muru_config::check_release_static(&table.static_dirs, &release_source)
        .map_err(|error| anyhow::anyhow!("[tool.muru] {error}"))?;

    let mut statics = statics::Laid::of(
        &table.static_dirs,
        &print_config::table_name(source.as_deref(), "static"),
        false,
    );

    match serve {
        Some(mode) => statics.over(&mode.statics),
        None => {
            if let Some(local) = &serving.local {
                statics.over(&statics::Laid::of(
                    &local_static,
                    &format!("[[static]] in {}", local.display()),
                    true,
                ));
            }

            for entry in &args.static_dirs {
                statics.lay(entry.clone(), print_config::COMMAND_LINE, true);
            }
        }
    }

    let static_dirs = statics.entries.clone();

    // Section 4.14 (issue 1172): the client classes that apply to the
    // application, the highest level first: the serve files' or
    // muru.local.toml's, then the project's own. A name a level above
    // has replaces the same name below it, and the lists are read here,
    // so one that cannot be read refuses the start.

    muru_config::check_client_classes(&table.client_class)
        .map_err(|error| anyhow::anyhow!("[tool.muru] {error}"))?;

    let mut class_levels = match serve {
        Some(mode) => mode.classes.clone(),
        None => local_classes.into_iter().collect(),
    };

    class_levels.push(muru_controller::clients::Level {
        classes: table.client_class.clone(),
        directory: project.canonicalize().unwrap_or_else(|_| project.clone()),
        definition: "the project's definition".to_owned(),
        by: "the project".to_owned(),
    });
    let classes = muru_controller::clients::layer(&class_levels, &[], "", "");
    muru_controller::clients::ClientPolicies::scoped(classes.classes.clone())
        .map_err(|error| anyhow::anyhow!("{error}"))?;

    // Section 11.2: the request filters, by the same levels.

    let filters = match serve {
        Some(mode) => run_filters::Levels::of_serve(&mode.filters, &table.request_filter)?,
        None => run_filters::Levels::of_run(&local_filters, &table.request_filter)?,
    };

    // Issues 849 and 850: the places the application is given, and what
    // it serves checked against them, as a deploy checks a release.

    let absolute = project.canonicalize().unwrap_or_else(|_| project.clone());

    let places = match serve {
        Some(mode) => places::for_serve(&absolute, &mode.places)?,
        None => places::for_run(
            &absolute,
            &args
                .name
                .clone()
                .unwrap_or_else(|| app_name(&absolute, &entrypoint)),
            serving.data_dir.as_deref(),
        ),
    };

    // Issues 1030 and 1042: the project's named places and its vars,
    // given as this way of running gives them and resolved against the
    // places above.

    let given = match serve {
        Some(mode) => mode.given.clone(),
        None => places::run_given(
            &absolute,
            &places::Tables {
                places: run_table.places.clone(),
                vars: run_table.vars.clone(),
            },
            serving.local.as_deref().map(|file| (file, &local_names)),
            &places::Tables::of_flags(&args.places, &args.vars),
        )?,
    };

    let places = places::with_named(
        places,
        &table,
        &given,
        &places::uses(&table, &static_dirs, &env),
        &places::var_uses(&table, &env),
        &absolute,
        if serve.is_some() {
            places::Way::Serve
        } else {
            places::Way::Run
        },
    )?;

    // Issue 1246: the application the templates are filled for. The
    // revision is the commit the project's checkout is at, asked of git
    // only when a template names it, and in a container the one the
    // image was built with gives; the first release is r1, and a reload
    // names each later one.

    let app_uses = places::app_uses(&table, &env, &given);
    let uses_revision = app_uses.iter().any(|name| name == "revision");

    let revision = match serve {
        Some(mode) => mode.revision.clone(),
        None if uses_revision => release_metadata::commit(&absolute),
        None => None,
    };

    let revision_unknown = (uses_revision && revision.is_none()).then(|| {
        places::revision_unknown(if serve.is_some() {
            places::SERVE_REVISION
        } else {
            places::RUN_REVISION
        })
    });

    let places = places.for_app(places::app(
        &args
            .name
            .clone()
            .unwrap_or_else(|| app_name(&absolute, &entrypoint)),
        "r1",
        revision,
    ));

    check_places(&places, &absolute, &table, &statics)?;

    // Section 4.6: the table's own limits on a request, those of its
    // rules for some of its requests, and its groups' queues.

    let served = muru_config::check_served_limits(
        table.max_body_size.as_deref(),
        table.timeouts.as_ref(),
        table.websocket_max_message_size.as_deref(),
    )
    .map_err(|error| anyhow::anyhow!("[tool.muru] {error}"))?;

    let requests = muru_controller::requests::messages(&table.requests)
        .map_err(|error| anyhow::anyhow!("[tool.muru] {error}"))?;
    let rewrite = muru_controller::requests::rewrite_messages(&table.rewrite)
        .map_err(|error| anyhow::anyhow!("[tool.muru] {error}"))?;

    for (name, group) in &table.groups {
        group_queue_timeout(group)
            .map_err(|error| anyhow::anyhow!("[tool.muru.groups.{name}] {error}"))?;
    }

    let mut secret_lines: Vec<Result<String, String>> = secret_bindings::named(&table)
        .iter()
        .map(|named| {
            secrets
                .source(named)
                .map(|source| format!("secret {} ({}): {source}", named.secret, named.variable))
        })
        .collect();
    secret_lines.extend(secrets.unused(&table).into_iter().map(Ok));

    Ok(Resolved {
        secrets: Arc::new(secrets),
        secret_lines,
        revision_unknown,
        served,
        requests,
        request_rules: table.requests.clone(),
        rewrite,
        rewrite_rules: table.rewrite.clone(),
        entrypoint,
        python: table.python.clone(),
        build: table.build.clone(),
        local_build_when,
        interface,
        factory,
        reflection: table.reflection.unwrap_or(false),
        handoff: table.handoff,
        grpc_web_origins: table.grpc_web_origins.clone(),
        processes,
        threads: args.threads.or(table.threads).unwrap_or(DEFAULT_THREADS),
        sync_threads: args
            .sync_threads
            .or(table.sync_threads)
            .unwrap_or(DEFAULT_SYNC_THREADS),
        event_loop: args.event_loop.or(table.event_loop).unwrap_or_default(),
        concurrency: args
            .concurrency
            .or(table.concurrency)
            .unwrap_or(DEFAULT_CONCURRENCY),
        max_queued_requests: table.max_queued_requests.unwrap_or(0),
        preload: args
            .preload
            .or(table.preload)
            .unwrap_or(muru_config::Preload::Auto),
        hooks: args.hooks.clone().or(table.hooks),
        preload_modules: table.preload_modules,
        instrumentation,
        tracing,
        tracing_from_local,
        tracing_middleware: table.tracing_middleware,
        tracing_entry,
        lazy_imports,
        lazy_imports_from_local,
        import_report,
        import_report_from_local,
        project,
        source,
        groups: table.groups,
        scaling: table.scaling,
        mounts: table.mounts,
        accel_redirect: table.accel_redirect.unwrap_or(false),
        cgi_local_redirect: table.cgi_local_redirect.unwrap_or(false),
        sendfile_roots: table.sendfile_roots,
        sendfile_header: table.sendfile_header,
        statics,
        classes,
        filters,
        instrumentation_from_local: over,
        error_pages: table.error_pages,
        error_override: table.error_override,
        logging: match table.logging {
            Some(logging) => {
                if let Some(python) = &logging.python {
                    python
                        .check()
                        .map_err(|error| anyhow::anyhow!("[tool.muru.logging.python] {error}"))?;
                }

                Some(logging)
            }
            None => None,
        },
        switch_interval_us: match (args.switch_interval, &table.switch_interval) {
            (Some(us), _) => Some(us),
            (None, Some(text)) => Some(
                muru_config::parse_switch_interval(text)
                    .map_err(|error| anyhow::anyhow!("[tool.muru] switch_interval: {error}"))?,
            ),
            (None, None) => None,
        },
        max_requests,
        max_lifetime: match (args.max_lifetime, &table.max_lifetime) {
            (Some(lifetime), _) => Some(lifetime),
            (None, Some(text)) => Some(
                muru_config::parse_duration(text)
                    .map_err(|error| anyhow::anyhow!("[tool.muru] max_lifetime: {error}"))?,
            ),
            (None, None) => None,
        },
        max_surge,
        max_unavailable,
        timeouts: table.timeouts,
        memory: table.memory,
        env,
        env_file_names,
        serving,
        given,
        places,
        declared_places: table.places.clone(),
        declared_vars: table.vars.clone(),
        layers,
    })
}

/// Check what a run serves against its places (issue 849): the layout,
/// every file hint root of every mount, the media part among them, and
/// every static entry's directory, so only the media part is served.
fn check_places(
    places: &muru_controller::places::Places,
    project: &Path,
    table: &muru_config::ToolMuru,
    statics: &statics::Laid,
) -> anyhow::Result<()> {
    if let Some(dirs) = &places.data {
        dirs.check().map_err(anyhow::Error::msg)?;
    }

    let provided = places.provided();
    let mounts = std::iter::once(("", &table.sendfile_roots)).chain(table.mounts.iter().map(
        |(name, mount)| {
            (
                name.as_str(),
                mount
                    .sendfile_roots
                    .as_ref()
                    .unwrap_or(&table.sendfile_roots),
            )
        },
    ));

    for (mount, roots) in mounts {
        let label = if mount.is_empty() {
            "[tool.muru] sendfile_roots".to_owned()
        } else {
            format!("[tool.muru] mount {mount}: sendfile_roots")
        };

        for root in roots {
            // A root in a place the run does not have, media: with no
            // data directory, is nowhere; one in a named place says why
            // it cannot be a root.

            let path = match muru_config::resolve_root(root, project, &provided) {
                Ok((path, _)) => path,
                Err(error) if muru_config::places::used_name(root).is_some() => {
                    anyhow::bail!("{label}: {error}")
                }
                Err(_) => continue,
            };

            if let Some(dirs) = &places.data {
                muru_config::places::check_served(&label, &path, dirs)
                    .map_err(anyhow::Error::msg)?;
            }
        }
    }

    let Some(dirs) = &places.data else {
        return Ok(());
    };

    for entry in &statics.entries {
        let machine = statics.machine(&entry.path);
        let (dir, _) = places::static_directory(&entry.dir, machine, project, places)
            .map_err(|error| anyhow::anyhow!("static {}: {error}", entry.path))?;
        muru_config::places::check_served(&format!("static {}", entry.path), &dir, dirs)
            .map_err(anyhow::Error::msg)?;
    }

    Ok(())
}

/// A host's named groups as the edge connects them: each group's sockets
/// with the paths that select it.
fn group_sockets(
    host: &HostProcess,
    groups: &std::collections::BTreeMap<String, muru_config::Group>,
    max_queued_requests: usize,
) -> Vec<muru_edge::routing::GroupSockets> {
    group_sockets_from(&host.group_sockets, groups, max_queued_requests)
}

/// Named groups' sockets, as the host announced them, with the paths
/// each group serves from the project table.
fn group_sockets_from(
    announced: &[(String, Vec<PathBuf>)],
    groups: &std::collections::BTreeMap<String, muru_config::Group>,
    max_queued_requests: usize,
) -> Vec<muru_edge::routing::GroupSockets> {
    announced
        .iter()
        .map(|(name, sockets)| muru_edge::routing::GroupSockets {
            queue_timeout: groups
                .get(name)
                .and_then(|group| group_queue_timeout(group).ok())
                .flatten(),
            max_queued_requests: groups
                .get(name)
                .and_then(|group| group.max_queued_requests)
                .unwrap_or(max_queued_requests),
            name: name.clone(),
            paths: groups
                .get(name)
                .map(|group| group.paths.clone())
                .unwrap_or_default(),
            client_classes: groups
                .get(name)
                .and_then(|group| group.matches.as_ref())
                .map(|matches| matches.client_class.clone())
                .unwrap_or_default(),
            hosts: groups
                .get(name)
                .and_then(|group| group.matches.as_ref())
                .map(|matches| {
                    matches
                        .host
                        .iter()
                        .map(|host| muru_edge::routing::normalize(host).into_owned())
                        .collect()
                })
                .unwrap_or_default(),
            methods: groups
                .get(name)
                .and_then(|group| group.matches.as_ref())
                .map(|matches| {
                    matches
                        .method
                        .iter()
                        .map(|method| method.trim().to_ascii_uppercase())
                        .collect()
                })
                .unwrap_or_default(),
            sockets: sockets.clone(),
        })
        .collect()
}

/// Keep a control connection to a host for the run (section 5.9, issue
/// 988): the first connection, when one could be made, and the receiver
/// of everything after it, what the host says and the end of each
/// connection, which the run's loop answers with whether to connect
/// again. A host with no connection yet is tried again in the background.
async fn host_control(
    host: &HostProcess,
) -> (
    Option<muru_controller::host::HostControl>,
    tokio::sync::mpsc::Receiver<muru_controller::host::ControlEvent>,
) {
    use muru_controller::host::ControlEvent;

    // Section 10.14: a new host has no restart of every worker under
    // way, whatever the last one was doing; one that has says so once
    // connected.

    run_admin::set_restart(None);

    let (sender, mut events) = tokio::sync::mpsc::channel(32);

    tokio::spawn(muru_controller::host::keep_control(
        sender,
        host.control_path(),
        None,
        |event| event,
    ));

    // The first thing said is the connection, or that none could be made.

    let control = match events.recv().await {
        Some(ControlEvent::Attached { control, .. }) => Some(control),
        Some(ControlEvent::Ended { failed, answer, .. }) => {
            if let Some(error) = failed {
                muru_common::muru_println!("no control connection to the host: {error:#}");
            }

            let _ = answer.send(true);
            None
        }
        Some(ControlEvent::Message(_)) | None => None,
    };

    (control, events)
}

/// What a worker takes at once, as its HELLO declared it: the threads of
/// its shared pool, its event loop's concurrency, or both when it serves
/// WSGI and ASGI. A mount's own threads or concurrency are on the
/// mount's line.
fn capacity(worker: Option<muru_edge::link::WorkerStatus>, threads: usize) -> String {
    let threads_of = |count: usize| admin::counted(count, "thread", "threads");

    match worker {
        Some(worker) if worker.shared_threads > 0 && worker.concurrency > 0 => format!(
            "{} and an event loop of concurrency {}",
            threads_of(worker.shared_threads),
            worker.concurrency
        ),
        Some(worker) if worker.concurrency > 0 => format!("concurrency {}", worker.concurrency),
        Some(worker) => threads_of(worker.shared_threads),
        None => threads_of(threads),
    }
}

/// A count of workers and what each takes, for the start-up lines.
fn workers(count: usize, capacity: &str) -> String {
    format!(
        "{} of {capacity}",
        admin::counted(count, "worker", "workers")
    )
}

/// What a named group serves: its path prefixes and client classes.
fn group_serves(group: &muru_config::Group) -> String {
    let classes = group
        .matches
        .as_ref()
        .map(|matches| matches.client_class.join(", "))
        .filter(|classes| !classes.is_empty());
    let asks = group.matches.as_ref().map_or_else(String::new, |matches| {
        admin::group_asks(
            &matches
                .host
                .iter()
                .map(|host| muru_edge::routing::normalize(host).into_owned())
                .collect::<Vec<_>>(),
            &matches
                .method
                .iter()
                .map(|method| method.trim().to_ascii_uppercase())
                .collect::<Vec<_>>(),
        )
    });

    let serves = match (group.paths.join(", "), classes) {
        (paths, None) if paths.is_empty() => "every path".to_owned(),
        (paths, None) => paths,
        (paths, Some(classes)) if paths.is_empty() => format!("client classes {classes}"),
        (paths, Some(classes)) => format!("{paths} and client classes {classes}"),
    };

    format!("{serves}{asks}{}", admin::group_mounts(&group.mounts))
}

/// What a named mount serves, from where, and with which threads or
/// limits of its own.
fn mount_serves(mount: &muru_config::Mount) -> String {
    let mut serves = if mount.path.is_empty() {
        format!("serves the gRPC services of {}", mount.entrypoint)
    } else {
        format!("serves {} from {}", mount.path, mount.entrypoint)
    };

    match mount.threads {
        Some(muru_config::MountThreads::Fixed(threads)) => {
            serves.push_str(&format!(" on {threads} threads of its own"));
        }
        Some(muru_config::MountThreads::Borrowing(threads)) => serves.push_str(&format!(
            " on {} threads of its own, borrowing shared ones up to {}",
            threads.reserved, threads.max
        )),
        None => {}
    }

    let sockets = |count: usize| admin::counted(count, "open WebSocket", "open WebSockets");

    match (mount.concurrency, mount.max_connections) {
        (Some(concurrency), Some(connections)) => serves.push_str(&format!(
            " with concurrency {concurrency} of its own and up to {}",
            sockets(connections)
        )),
        (Some(concurrency), None) => {
            serves.push_str(&format!(" with concurrency {concurrency} of its own"));
        }
        (None, Some(connections)) => {
            serves.push_str(&format!(" with up to {}", sockets(connections)));
        }
        (None, None) => {}
    }

    if mount.internal.unwrap_or(false) {
        serves.push_str(", to internal redirects only");
    }

    serves
}

/// The named mounts as the edge selects them, with their redirect
/// settings (section 4.10), the release's where a mount is silent.
/// The application's own directories of files as the edge serves them
/// (section 4.9), each under the project when relative and checked to
/// be a directory.
fn static_paths(resolved: &Resolved) -> anyhow::Result<Vec<muru_edge::routing::StaticPath>> {
    resolved
        .statics
        .entries
        .iter()
        .map(|entry| {
            // Issues 849 and 850: a directory Muru provides may be empty
            // or missing until the application fills it, its requests
            // reaching the application meanwhile; any other must be there.

            let (directory, within) = places::static_directory(
                &entry.dir,
                resolved.statics.machine(&entry.path),
                &resolved.project,
                &resolved.places,
            )
            .map_err(|error| anyhow::anyhow!("static {}: {error}", entry.path))?;
            anyhow::ensure!(
                within.is_some() || directory.is_dir(),
                "static {}: {} is not a directory",
                entry.path,
                directory.display()
            );
            let cache = entry.cache.as_ref();
            let max_age = cache
                .and_then(|cache| cache.max_age.as_deref())
                .map(|text| {
                    muru_config::parse_duration(text)
                        .map(|duration| duration.as_secs())
                        .map_err(|error| {
                            anyhow::anyhow!("static {}: cache.max_age: {error}", entry.path)
                        })
                })
                .transpose()?
                .unwrap_or(0);
            let except = cache.map(|cache| cache.except.clone()).unwrap_or_default();
            let route =
                muru_edge::static_files::StaticRoute::new(&muru_edge::static_files::Settings {
                    directory: &directory.display().to_string(),
                    index: &entry.index,
                    fallback_file: entry.fallback.as_deref().unwrap_or_default(),
                    cache_max_age_s: max_age,
                    cache_immutable: cache.and_then(|cache| cache.immutable).unwrap_or(false),
                    cache_except: &except,
                    no_redirect_slash: entry.redirect_slash == Some(false),
                    case_insensitive: entry.case.as_deref() == Some("insensitive"),
                    owner: None,
                })
                .map_err(|error| anyhow::anyhow!("static {}: {error}", entry.path))?;
            Ok(muru_edge::routing::StaticPath {
                prefix: muru_edge::routing::group_prefix(&entry.path),
                route: Arc::new(route),
            })
        })
        .collect()
}

fn mount_paths(resolved: &Resolved) -> Vec<muru_edge::routing::MountPath> {
    resolved
        .mounts
        .iter()
        .map(|(name, mount)| muru_edge::routing::MountPath {
            name: name.clone(),
            path: mount.path.clone(),
            internal: mount.internal.unwrap_or(false),
            accept_redirects_from: mount.accept_redirects_from.clone(),
            accel_redirect: mount.accel_redirect.unwrap_or(resolved.accel_redirect),
            cgi_local_redirect: mount
                .cgi_local_redirect
                .unwrap_or(resolved.cgi_local_redirect),
        })
        .collect()
}

/// The application's name, as the edge labels it and the host names it
/// for muru.context(): the one the project names (`app` in its
/// `[tool.muru]` table, else its `[project] name`), else the top-level
/// module of its entrypoint, underscores as hyphens.
pub(crate) fn app_name(project: &Path, entrypoint: &str) -> String {
    if let Some(name) = project_name(project) {
        return name;
    }

    let module = entrypoint.split(':').next().unwrap_or(entrypoint);
    let top = module.split('.').next().unwrap_or(module);

    if top.is_empty() {
        "default".to_owned()
    } else {
        top.replace('_', "-")
    }
}

/// The application the project names (issue 1121): `app` in its
/// settings, muru.toml's or pyproject.toml's `[tool.muru]`, else
/// `[project] name` from its pyproject.toml, normalized as Python package
/// names are, when it makes a valid application name. Every command that
/// takes the project's application when none is named starts here.
pub(crate) fn project_name(project: &Path) -> Option<String> {
    if let Ok(Some((_, table))) = muru_config::load_project(project)
        && let Some(app) = table.app
    {
        return Some(app);
    }

    let text = std::fs::read_to_string(project.join("pyproject.toml")).ok()?;
    let file: toml::Table = text.parse().ok()?;
    let name = file.get("project")?.get("name")?.as_str()?;
    let normalized = name.to_ascii_lowercase().replace(['_', '.'], "-");

    muru_config::valid_name(&normalized).then_some(normalized)
}

/// Section 9.17: make the run's services those the project declares now,
/// for the release that serves: at the start, and again when a reload
/// starts a new release. What cannot be read or started is said, and the
/// application is served all the same.
async fn take_services(
    services: &run_services::Shared,
    choice: &run_services::Choice,
    project: &Path,
    served: &run_admin::Served,
    label: &str,
    release: u32,
    places: &muru_controller::places::Places,
) {
    let tables = run_services::declared(project)
        .and_then(|declared| run_services::chosen(&declared, choice));

    let tables = match tables {
        Ok(tables) => tables,
        Err(error) => {
            muru_common::muru_println!("warning: the project's services are not run: {error}");
            return;
        }
    };

    let (python, pythonpath) = served
        .interpreter
        .lock()
        .expect("interpreter poisoned")
        .clone();

    let context = project_commands::Context {
        app: label.to_owned(),
        release: format!("r{release}"),
        project: project.to_path_buf(),
        python,
        pythonpath,
        env: served.env(),
        base: served.base.clone(),
        places: places.clone().for_release(&format!("r{release}")),
        secrets: Arc::clone(&served.secrets),
    };

    for (name, error) in services.lock().await.take(&tables, &context) {
        muru_common::muru_println!("error: service {name} could not be started: {error}");
    }
}

/// The line that marks SIGTERM under `muructl serve`: what readiness does
/// and how long the delay and the drain may take.
fn stopping_line(policy: &muru_controller::shutdown::Policy) {
    let budget = muru_config::format_duration(policy.budget);

    let plan = if policy.delay.is_zero() {
        format!("draining for up to {budget}")
    } else {
        format!(
            "serving for the shutdown delay of {}, then draining for up to {budget}",
            muru_config::format_duration(policy.delay)
        )
    };

    muru_common::log::line_of_kind(
        muru_common::log::Stream::Stdout,
        "serve.stopping",
        "muru",
        format_args!("stopping: readiness now fails; {plan}"),
    );
}

/// The entry of the certificate store that `--tls-cert` or `tls_cert`
/// names, when it is written `certs:NAME`.
fn store_certificate(certificate: &Path) -> Option<&str> {
    certificate
        .to_str()
        .and_then(|text| text.strip_prefix(muru_config::CERTS_PREFIX))
}

/// How TLS was set up: the listener configuration and, for a development
/// certificate, where it came from.
struct Tls {
    https: muru_edge::Https,
    development: Option<muru_controller::certs::Managed>,
}

/// The HTTPS listener for --https, --https-only or --tls-cert (section 13.1).
/// A relative certificate or key path is the project's, as --chdir makes
/// every other path. With no certificate named, the development
/// certificate is asked to carry the names of the application `app`.
fn tls(
    args: &RunArgs,
    serving: &Serving,
    project: &Path,
    app: &str,
) -> anyhow::Result<Option<Tls>> {
    if !serving.tls() {
        return Ok(None);
    }

    let entry = serving.tls_cert.as_deref().and_then(store_certificate);

    let (chain, key, development) = match (&serving.tls_cert, &serving.tls_key) {
        // An entry of the certificate store, both files of it. The
        // development certificate named this way is asked for as it is
        // with no certificate named.
        (Some(_), _) if entry.is_some_and(|entry| entry != muru_controller::certs::MANAGED) => {
            let reference = muru_config::Certificate::Store(format!(
                "{}{}",
                muru_config::CERTS_PREFIX,
                entry.unwrap_or_default()
            ));
            let (certificate, key) =
                muru_controller::certs::Store::in_state(&muru_controller::locations::user_state())
                    .files(&reference, false)
                    .map_err(anyhow::Error::msg)?;
            let (chain, key) = muru_edge::tls::load_pem_files(&certificate, &key)?;
            (chain, key, None)
        }
        (Some(certificate), Some(key)) if entry.is_none() => {
            let (chain, key) =
                muru_edge::tls::load_pem_files(&project.join(certificate), &project.join(key))?;
            (chain, key, None)
        }
        _ => {
            let certificate = devcert::obtain(app, &serving.hosts)?;
            let (chain, key) =
                muru_edge::tls::load_pem_files(&certificate.certificate, &certificate.key)?;
            (chain, key, Some(certificate))
        }
    };

    Ok(Some(Tls {
        https: muru_edge::Https {
            listen: addresses(args, serving).1,
            config: muru_edge::tls::server_config(chain, key)?,
            only: serving.https_only,
        },
        development,
    }))
}

/// What to say when a project has both a muru.toml and a `[tool.muru]`
/// table in its pyproject.toml: the first is used and the second is not
/// read, and the two are never merged.
pub(crate) fn passed_over_note(project: &Path) -> Option<String> {
    muru_config::passed_over(project).map(|pyproject| {
        format!(
            "{} is used for the project's settings; the [tool.muru] table in {} is not read",
            project.join("muru.toml").display(),
            pyproject.display()
        )
    })
}

/// The interpreter to run the host with (sections 8.1 and 13.1): --python
/// as a path or a request, else the active virtualenv, else the project's
/// own .venv, else the project's request through the developer's own uv,
/// else python3 on PATH; probed, so an interpreter that cannot run Muru or
/// is outside requires-python fails here, before anything starts.
fn interpreter(
    args: &RunArgs,
    resolved: &Resolved,
    built: bool,
) -> anyhow::Result<muru_provision::Resolved> {
    let uv = muru_provision::Uv::find(None);
    let isolation = muru_provision::Isolation::default();

    // After a build the environment just made is what runs: the flag's
    // Python was what it was built with, and a request is satisfied by it.

    let inputs = muru_provision::Inputs {
        mode: muru_provision::Mode::Development,
        flag: if built { None } else { args.python.as_deref() },
        table: resolved.python.as_deref(),
        project: &resolved.project,
        always: false,
        uv: uv.as_ref(),
        isolation: &isolation,
    };

    Ok(muru_provision::resolve(&inputs)?)
}

/// `muructl check` (section 6.8): what `build` prepared, validated with no
/// side effects.
#[derive(Debug, Args)]
struct CheckArgs {
    /// The application as module:callable, or a project directory (or its
    /// pyproject.toml or muru.toml) whose [tool.muru] table names it.
    /// Without it, the project in --chdir or the current directory.
    #[arg(value_name = "ENTRYPOINT or PATH")]
    app: Option<String>,

    /// The interpreter, as muructl run takes it: a path (a relative one
    /// with a directory in it is the project's) or a version request.
    /// Without it: the active virtualenv, the project's .venv, the
    /// project's own request, python3 on PATH.
    #[arg(long, value_name = "PATH or VERSION")]
    python: Option<String>,

    /// The project directory, when the entrypoint is given; a relative
    /// path is taken from the directory the command runs in.
    #[arg(long, value_name = "DIR")]
    chdir: Option<PathBuf>,

    /// Fail on anything the import check finds, not only on an error.
    #[arg(long)]
    strict: bool,

    /// A .env file of NAME=VALUE lines, for settings the import reads;
    /// a relative path is the project's.
    #[arg(long, value_name = "FILE")]
    env_file: Option<PathBuf>,

    /// Record the load's imports and print the import report, as
    /// import_report does for a release: what each import cost, which
    /// entry point paid for it, and what to defer or load before the
    /// fork. The project's environment needs the unwrapt package.
    #[arg(long)]
    imports: bool,

    /// Print what the check found as one JSON document: the outcome,
    /// the interpreter used and each problem with its severity and what
    /// it concerns.
    #[arg(long)]
    json: bool,
}

/// The variables of a `.env` file, or why it cannot be used.
fn read_env_file(path: &Path) -> anyhow::Result<Vec<(String, String)>> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;

    muru_config::parse_env_file(&text)
        .map_err(|error| anyhow::anyhow!("{}: {error}", path.display()))
}

/// What the interpreter's check reports (muru.check).
#[derive(Debug, serde::Deserialize)]
struct CheckReport {
    ok: bool,
    #[serde(default)]
    muru: String,
    #[serde(default)]
    entrypoints: Vec<CheckEntrypoint>,
    #[serde(default)]
    hooks: Vec<String>,
    /// The `preload_modules` it imported, in order.
    #[serde(default)]
    modules: Vec<String>,
    #[serde(default)]
    instrumentation: Vec<CheckInstrument>,
    #[serde(default)]
    findings: Vec<CheckFinding>,
    #[serde(default)]
    errors: Vec<CheckError>,
    /// The load's import report (section 6.18), when it was recorded.
    #[serde(default)]
    imports: Option<serde_json::Value>,
}

/// An instrumentation module the check imported (section 6.15), with the
/// callbacks it defines.
#[derive(Debug, serde::Deserialize, serde::Serialize)]
struct CheckInstrument {
    module: String,
    #[serde(default)]
    callbacks: Vec<String>,
}

#[derive(Debug, serde::Deserialize, serde::Serialize)]
struct CheckEntrypoint {
    entrypoint: String,
    interface: String,
    #[serde(default)]
    factory: Option<String>,
    #[serde(default)]
    mount: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
struct CheckFinding {
    description: String,
    advice: String,
}

#[derive(Debug, serde::Deserialize)]
struct CheckError {
    error: String,
    #[serde(default)]
    traceback: String,
}

/// One thing `muructl check` found wrong, as `--json` gives it.
#[derive(Debug, serde::Serialize)]
struct CheckProblem {
    /// `error`, which fails the check, or `warning`, which fails it only
    /// under `--strict` when the import check found it.
    severity: &'static str,
    /// What it concerns: `settings`, `interpreter`, `runtime_library`,
    /// `source`, `data`, `import_check` or `application`.
    concerns: &'static str,
    /// The problem, as the text form says it.
    message: String,
    /// What to do about it, for a finding of the import check.
    #[serde(skip_serializing_if = "Option::is_none")]
    advice: Option<String>,
    /// The Python traceback, for an error raised while loading.
    #[serde(skip_serializing_if = "Option::is_none")]
    traceback: Option<String>,
}

/// The interpreter a check used.
#[derive(Debug, serde::Serialize)]
struct CheckInterpreter {
    /// Its executable.
    path: PathBuf,
    /// Its version, as `3.13.9`.
    version: String,
    /// `sys.implementation.cache_tag`, as `cpython-313`.
    cache_tag: String,
    /// Whether the GIL is disabled.
    free_threaded: bool,
    /// The interpreter and how it was chosen, as the text form says it.
    description: String,
}

/// The runtime library a check loaded the application with.
#[derive(Debug, serde::Serialize)]
struct CheckLibrary {
    /// The version the interpreter imports.
    version: String,
    /// Where it comes from, as the text form says it.
    description: String,
}

/// What `muructl check --json` prints (issue 1146): the outcome, what
/// was checked and every problem found.
#[derive(Debug, Default, serde::Serialize)]
struct CheckDocument {
    /// Whether the check passed, which is the exit status too.
    ok: bool,
    /// The project's directory.
    project: Option<PathBuf>,
    /// The file the project's settings came from, when there is one.
    file: Option<PathBuf>,
    /// The application's entrypoint.
    entrypoint: Option<String>,
    /// The interpreter used, once one was found.
    interpreter: Option<CheckInterpreter>,
    /// The runtime library, once it was provided.
    runtime_library: Option<CheckLibrary>,
    /// Each entrypoint loaded, with the interface it is served as.
    entrypoints: Vec<CheckEntrypoint>,
    /// The callbacks the hooks module defines.
    hooks: Vec<String>,
    /// The `preload_modules` imported, in order.
    preload_modules: Vec<String>,
    /// The instrumentation modules imported, with their callbacks.
    instrumentation: Vec<CheckInstrument>,
    /// Everything found wrong.
    problems: Vec<CheckProblem>,
    /// The import report, as `muructl debug imports --json` gives it,
    /// when one was recorded.
    imports: Option<serde_json::Value>,
}

/// A check as it goes: each thing found is said at once as text, or
/// kept for the one document `--json` prints.
struct Checking {
    json: bool,
    /// What is being checked, which an error that ends the check
    /// concerns.
    stage: &'static str,
    document: CheckDocument,
}

impl Checking {
    /// A line of the text form; nothing with `--json`.
    fn say(&self, line: impl std::fmt::Display) {
        if !self.json {
            println!("muru: check: {line}");
        }
    }

    /// Something that does not fail the check.
    fn warning(&mut self, concerns: &'static str, message: String) {
        self.say(format_args!("warning: {message}"));
        self.document.problems.push(CheckProblem {
            severity: "warning",
            concerns,
            message,
            advice: None,
            traceback: None,
        });
    }
}

/// `muructl check`: the check itself, then its outcome as text and an
/// error, or with `--json` as one document whatever happened, with the
/// same exit status.
async fn check(args: CheckArgs) -> anyhow::Result<i32> {
    let mut checking = Checking {
        json: args.json,
        stage: "settings",
        document: CheckDocument::default(),
    };

    let outcome = check_into(&args, &mut checking).await;

    if !args.json {
        anyhow::ensure!(outcome?, "the check failed");
        return Ok(0);
    }

    // What ended the check early is a problem like the others.

    if let Err(error) = &outcome {
        checking.document.problems.push(CheckProblem {
            severity: "error",
            concerns: checking.stage,
            message: format!("{error:#}"),
            advice: None,
            traceback: None,
        });
    }

    checking.document.ok = matches!(outcome, Ok(true));
    println!("{}", serde_json::to_string_pretty(&checking.document)?);
    Ok(i32::from(!checking.document.ok))
}

/// Validate a project the way `muructl run` would start it, and stop
/// there: the tables, the interpreter and its requirement, the runtime
/// library, then the application loaded in the interpreter under the
/// import check, with the mounts and hooks. Nothing is built or served.
/// Returns whether the check passed, or the error that ended it early.
async fn check_into(args: &CheckArgs, checking: &mut Checking) -> anyhow::Result<bool> {
    // The project and its tables resolve exactly as a run's would, so the
    // check sees what the run sees.

    let mut argv = vec!["muructl".to_owned(), "run".to_owned()];

    if let Some(app) = &args.app {
        argv.push(app.clone());
    }

    if let Some(dir) = &args.chdir {
        argv.push("--chdir".to_owned());
        argv.push(dir.display().to_string());
    }

    if let Some(python) = &args.python {
        argv.push("--python".to_owned());
        argv.push(python.clone());
    }

    let cli = Cli::try_parse_from(&argv).map_err(|error| anyhow::anyhow!("{error}"))?;
    let Command::Run(run_args) = cli.command else {
        anyhow::bail!("the check could not read its arguments as a run's");
    };
    let resolved = resolve(&run_args)?;
    let mut failed = false;

    // Absolute, so the document means the same wherever it is read.

    let absolute = |path: &Path| std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    checking.document.project = Some(absolute(&resolved.project));
    checking.document.file = resolved.source.as_deref().map(absolute);
    checking.document.entrypoint = Some(resolved.entrypoint.clone());

    if let Some(source) = &resolved.source {
        checking.say(format_args!(
            "[tool.muru] from {} is valid",
            source.display()
        ));
    }

    if let Some(note) = passed_over_note(&resolved.project) {
        checking.say(note);
    }

    checking.stage = "interpreter";
    let python = interpreter(&run_args, &resolved, false)?;
    checking.say(python.describe());

    checking.document.interpreter = Some(CheckInterpreter {
        path: python.python.clone(),
        version: python.probe.version.clone(),
        cache_tag: python.probe.cache_tag.clone(),
        free_threaded: python.probe.free_threaded,
        description: python.describe(),
    });

    checking.stage = "runtime_library";
    let library = provision::runtime(&python.probe).await?;

    for note in &library.notes {
        checking.say(note);
    }

    checking.say(library.describe());

    checking.document.runtime_library = Some(CheckLibrary {
        version: library.version.clone(),
        description: library.describe(),
    });

    if library.how == muru_provision::How::Fallback {
        checking.warning(
            "runtime_library",
            "the runtime library does not match muructl".to_owned(),
        );
    }

    // Section 8.2: a source nobody can write to, with no bytecode compiled
    // for this interpreter, recompiles on every start except under the
    // daemon, which redirects.

    let writable = {
        let probe = resolved.project.join(".muru-check-write");
        let ok = std::fs::write(&probe, b"").is_ok();
        let _ = std::fs::remove_file(&probe);
        ok
    };

    if !writable && !muru_provision::build::precompiled(&resolved.project, &python.probe.cache_tag)
    {
        checking.warning(
            "source",
            format!(
                "{} is not writable and holds no bytecode compiled for {}, so outside the daemon \
                 every start recompiles the application; muructl build --deployment compiles it",
                resolved.project.display(),
                python.probe.cache_tag
            ),
        );
    }

    // Issue 849: what muructl data check says of the data directory a
    // run of the project uses, when there is one yet.

    if let Some(dirs) = resolved
        .places
        .data
        .as_ref()
        .filter(|dirs| dirs.data.exists())
    {
        let data = muru_controller::places::describe(
            &resolved.project.display().to_string(),
            Some(dirs),
            "",
            muru_controller::host::Identity::current_uid(),
            None,
            false,
        );

        for warning in &data.warnings {
            checking.warning("data", warning.clone());
        }
    }

    // The application, loaded in the interpreter under the import check.

    checking.stage = "application";
    let mut command = tokio::process::Command::new(&python.python);
    command
        .arg("-m")
        .arg("muru.check")
        .arg("--app")
        .arg(&resolved.entrypoint)
        .arg("--interface")
        .arg(resolved.interface.as_str())
        .arg("--chdir")
        .arg(&resolved.project);

    if let Some(phase) = resolved.factory {
        command
            .arg("--factory")
            .arg("--factory-phase")
            .arg(phase.as_str());
    }

    if let Some(hooks) = &resolved.hooks {
        command.arg("--hooks").arg(hooks);
    }

    for module in &resolved.preload_modules {
        command.arg("--preload-module").arg(module);
    }

    // Section 6.6: what would run on uvloop, which the check then needs
    // to be importable, as the host does.

    for (mount, handoff) in uvloop_mounts(&resolved) {
        command.arg("--uvloop").arg(format!(
            "{mount}={}",
            handoff.map_or("", muru_config::Handoff::as_str)
        ));
    }

    // Section 6.15: the instrumentation modules, as the host is given them.

    let instrumentation = resolved.host_instrumentation_reporting(args.imports);

    if instrumentation.is_empty() {
        command.env_remove(muru_controller::host::INSTRUMENTATION_VARIABLE);
    } else {
        command.env(
            muru_controller::host::INSTRUMENTATION_VARIABLE,
            serde_json::to_string(&instrumentation)?,
        );
    }

    for (name, mount) in &resolved.mounts {
        command.arg("--mount").arg(format!(
            "{name}={}={}",
            mount.entrypoint,
            mount
                .interface
                .map_or("auto", |interface| interface.as_str())
        ));
    }

    if let Some(runtime) = &library.pythonpath {
        let existing = std::env::var("PYTHONPATH")
            .ok()
            .filter(|value| !value.is_empty());
        command.env(
            "PYTHONPATH",
            match existing {
                Some(existing) => format!("{}:{existing}", runtime.display()),
                None => runtime.display().to_string(),
            },
        );
    }

    for (name, value) in &resolved.env {
        if let muru_config::EnvValue::Plain(text) = value {
            command.env(name, text);
        }
    }

    // Issue 1165: the file is the project's when relative, as the same
    // flag of a run is, so the check reads what the run would.

    if let Some(file) = &args.env_file {
        command.envs(read_env_file(&resolved.project.join(file))?);
    }

    let output = command
        .output()
        .await
        .with_context(|| format!("running {}", python.python.display()))?;
    let stdout = String::from_utf8_lossy(&output.stdout);

    let report: CheckReport = match serde_json::from_str(stdout.trim()) {
        Ok(report) => report,
        Err(_) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            anyhow::bail!(
                "the interpreter did not report: {}",
                stderr
                    .lines()
                    .map(str::trim)
                    .rfind(|line| !line.is_empty())
                    .unwrap_or("no output")
            );
        }
    };

    if !report.muru.is_empty() && report.muru != library.version {
        checking.warning(
            "runtime_library",
            format!(
                "the interpreter imported muru {} where {} was provided",
                report.muru, library.version
            ),
        );
    }

    for instrument in &report.instrumentation {
        if instrument.callbacks.is_empty() {
            checking.say(format_args!(
                "instrumentation module {} defines no callbacks",
                instrument.module
            ));
        } else {
            checking.say(format_args!(
                "instrumentation module {} defines {}",
                instrument.module,
                instrument.callbacks.join(", ")
            ));
        }
    }

    for entrypoint in &report.entrypoints {
        let what = match &entrypoint.mount {
            Some(mount) => format!("mount {mount}: {}", entrypoint.entrypoint),
            None => entrypoint.entrypoint.clone(),
        };

        match entrypoint.factory.as_deref() {
            Some("worker") => checking.say(format_args!(
                "{what} is a factory called in each worker, so its application is not checked here"
            )),
            _ => checking.say(format_args!(
                "{what} is served as {}",
                interface_label(&entrypoint.interface)
            )),
        }
    }

    if !report.hooks.is_empty() {
        checking.say(format_args!(
            "hooks module {} defines {}",
            resolved.hooks.as_deref().unwrap_or("?"),
            report.hooks.join(", ")
        ));
    }

    if !report.modules.is_empty() {
        checking.say(format_args!(
            "preload_modules imported: {}",
            report.modules.join(", ")
        ));
    }

    for finding in &report.findings {
        checking.say(format_args!(
            "warning: {}; {}",
            finding.description, finding.advice
        ));

        checking.document.problems.push(CheckProblem {
            severity: "warning",
            concerns: "import_check",
            message: finding.description.clone(),
            advice: Some(finding.advice.clone()),
            traceback: None,
        });
    }

    // Section 6.18: the import report, with --imports or import_report.

    if let Some(imports) = &report.imports {
        let response = muru_proto::admin::v1::DebugResponse {
            workers: Vec::new(),
            release: imports["labels"]["release"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            host_json: imports.to_string(),
            ..muru_proto::admin::v1::DebugResponse::default()
        };
        let found = imports::document(&response, None, &imports::Filters::default())?;

        if !checking.json {
            print!("{}", imports::render(&found));
        }

        checking.document.imports = Some(found);
    } else if args.imports {
        checking.say("no import report was recorded; the reason is above");
    }

    for error in &report.errors {
        checking.say(format_args!("error: {}", error.error));

        if !checking.json {
            eprint!("{}", error.traceback);
        }

        checking.document.problems.push(CheckProblem {
            severity: "error",
            concerns: "application",
            message: error.error.clone(),
            advice: None,
            traceback: Some(error.traceback.clone()).filter(|traceback| !traceback.is_empty()),
        });

        failed = true;
    }

    if !report.ok {
        failed = true;
    }

    if args.strict && !report.findings.is_empty() {
        checking.say(format_args!(
            "{} finding(s) fail the check under --strict",
            report.findings.len()
        ));
        failed = true;
    }

    checking.document.entrypoints = report.entrypoints;
    checking.document.hooks = report.hooks;
    checking.document.preload_modules = report.modules;
    checking.document.instrumentation = report.instrumentation;

    if !failed {
        checking.say(format_args!("{} passed", resolved.entrypoint));
    }

    Ok(!failed)
}

/// An interface as the check names it.
fn interface_label(interface: &str) -> &str {
    match interface {
        "wsgi" => "WSGI",
        "asgi" => "ASGI",
        "grpc" => "gRPC",
        other => other,
    }
}

/// Development mode: one host with forked workers behind an embedded edge,
/// replaced by a new one when --reload sees a source change.
async fn run(args: RunArgs) -> anyhow::Result<()> {
    run_with(args, None, None, None).await
}

/// What hears a release's relay in a run: its counts go to the metrics
/// and its stalls to muructl events (section 11.3). Its lines reach the
/// terminal through the relay's own output.
fn relay_watcher(
    label: &str,
    release: &str,
    events: &Arc<run_admin::RunEvents>,
) -> muru_controller::host::RelayWatcher {
    let (label, release) = (label.to_owned(), release.to_owned());
    let events = Arc::clone(events);

    Arc::new(move |news| match news {
        muru_controller::host::RelayNews::Dropped(total) => {
            run_admin::set_output_dropped(&label, &release, total);
        }
        muru_controller::host::RelayNews::Event {
            kind,
            level,
            message,
        } => events.record(&kind, &format!("{label}@{release}"), &level, &message),
        muru_controller::host::RelayNews::Ended { .. } => {}
    })
}

/// The mounts whose applications run on uvloop if they need an event loop
/// (section 6.6), each with the interface it hands requests to, the
/// default mount's under the empty name: those the workers of each group
/// set to uvloop serve. An optional group is left out, as the release is
/// ready without it.
fn uvloop_mounts(resolved: &Resolved) -> BTreeMap<String, Option<muru_config::Handoff>> {
    let uvloop = muru_config::EventLoop::Uvloop;
    let mut found = BTreeMap::new();
    let groups = std::iter::once((resolved.event_loop, &[][..])).chain(
        resolved
            .groups
            .values()
            .filter(|group| group.optional != Some(true))
            .map(|group| {
                (
                    group.event_loop.unwrap_or(resolved.event_loop),
                    group.mounts.as_slice(),
                )
            }),
    );

    for (_, served) in groups.filter(|(event_loop, _)| *event_loop == uvloop) {
        found.insert(String::new(), resolved.handoff);
        found.extend(
            resolved
                .mounts
                .iter()
                .filter(|(name, _)| served.is_empty() || served.contains(name))
                .map(|(name, mount)| (name.clone(), mount.handoff)),
        );
    }

    found
}

/// The host's settings for a release of a run or a serve, from the
/// project's settings as resolved: checked as the run starts, and built
/// again from the settings read afresh when a reload follows a change to
/// a settings file (issue 783).
fn host_spec(
    args: &RunArgs,
    resolved: &Resolved,
    serve: Option<&serve::Mode>,
    label: &str,
    release: &str,
    python: PathBuf,
    pythonpath: Option<PathBuf>,
) -> anyhow::Result<HostSpec> {
    let timeouts = worker_timeouts(&args.timeouts, resolved.timeouts.as_ref())?;
    let memory = memory_policy(&args.memory, resolved.memory.as_ref())?;

    let groups = resolved
        .groups
        .iter()
        .map(|(name, group)| {
            muru_config::check_swap(
                group.max_surge.unwrap_or(resolved.max_surge),
                group.max_unavailable.unwrap_or(resolved.max_unavailable),
            )
            .map_err(|error| anyhow::anyhow!("[tool.muru.groups.{name}] {error}"))?;

            Ok(muru_controller::host::HostGroup {
                name: name.clone(),
                processes: group.processes.unwrap_or(resolved.processes),
                threads: group.threads.unwrap_or(resolved.threads),
                sync_threads: group.sync_threads.unwrap_or(resolved.sync_threads),
                event_loop: group.event_loop.unwrap_or(resolved.event_loop),
                concurrency: group.concurrency.unwrap_or(resolved.concurrency),
                timeouts: group_timeouts(name, group.timeouts.as_ref(), &timeouts)?,
                memory: group_memory(name, group.memory.as_ref(), &memory)?,
                switch_interval_us: match &group.switch_interval {
                    Some(text) => {
                        Some(muru_config::parse_switch_interval(text).map_err(|error| {
                            anyhow::anyhow!("[tool.muru.groups.{name}] switch_interval: {error}")
                        })?)
                    }
                    None => resolved.switch_interval_us,
                },
                max_requests: match group.max_requests {
                    Some(0) => {
                        anyhow::bail!("[tool.muru.groups.{name}] max_requests must be at least 1")
                    }
                    Some(count) => Some(count),
                    None => resolved.max_requests,
                },
                max_lifetime: match &group.max_lifetime {
                    Some(text) => {
                        let lifetime = muru_config::parse_duration(text).map_err(|error| {
                            anyhow::anyhow!("[tool.muru.groups.{name}] max_lifetime: {error}")
                        })?;
                        anyhow::ensure!(
                            !lifetime.is_zero(),
                            "[tool.muru.groups.{name}] max_lifetime must be longer than nothing"
                        );
                        Some(lifetime)
                    }
                    None => resolved.max_lifetime,
                },
                max_surge: group.max_surge.unwrap_or(resolved.max_surge),
                max_unavailable: group.max_unavailable.unwrap_or(resolved.max_unavailable),
                optional: group.optional.unwrap_or(false),
                mounts: group.mounts.clone(),
            })
        })
        .collect::<anyhow::Result<Vec<_>>>()?;

    let base = resolved.serving.start.base();
    let (env, shown_env) =
        host_env(resolved, &python, label, release).map_err(anyhow::Error::msg)?;

    let mut spec = HostSpec {
        python,
        pythonpath,
        pycache_prefix: None,
        bytecode: None,
        clean_env: base.is_some(),
        development: !args.public,
        app: resolved.entrypoint.clone(),
        name: Some(label.to_owned()),
        release: None,
        interface: resolved.interface,
        factory: resolved.factory,
        reflection: resolved.reflection,
        handoff: resolved.handoff,
        processes: resolved.processes,
        threads: resolved.threads,
        sync_threads: resolved.sync_threads,
        event_loop: resolved.event_loop,
        concurrency: resolved.concurrency,
        preload: resolved.preload,
        hooks: resolved.hooks.clone(),
        preload_modules: resolved.preload_modules.clone(),
        instrumentation: resolved.host_instrumentation(),
        chdir: Some(resolved.project.clone()),
        tcp_base_port: (args.link == Link::Tcp).then_some(args.tcp_base_port),
        single: args.single,
        hold_before_fork: false,
        detach_to: None,
        relay: muru_controller::host::RelaySettings::default(),
        groups,
        mounts: resolved
            .mounts
            .iter()
            .map(|(name, mount)| muru_controller::host::HostMount {
                name: name.clone(),
                path: mount.path.clone(),
                entrypoint: mount.entrypoint.clone(),
                interface: mount.interface.unwrap_or(muru_config::Interface::Auto),
                threads: mount.threads,
                concurrency: mount.concurrency,
                max_connections: mount.max_connections,
                handoff: mount.handoff,
                sendfile_roots: muru_config::worker_root_paths(
                    mount
                        .sendfile_roots
                        .as_deref()
                        .unwrap_or(&resolved.sendfile_roots),
                    &resolved.project,
                    &resolved.places.provided(),
                ),
                sendfile_header: mount
                    .sendfile_header
                    .clone()
                    .or_else(|| resolved.sendfile_header.clone()),
            })
            .collect(),
        logging: resolved
            .logging
            .as_ref()
            .and_then(|logging| logging.python.clone())
            .unwrap_or_default(),
        switch_interval_us: resolved.switch_interval_us,
        max_requests: resolved.max_requests,
        max_lifetime: resolved.max_lifetime,
        max_surge: resolved.max_surge,
        max_unavailable: resolved.max_unavailable,
        soft_timeout: timeouts.soft,
        hard_timeout: timeouts.hard,
        hard_drain_grace: timeouts.hard_drain_grace,
        shutdown_timeout: timeouts.shutdown,
        websocket_drain_grace: timeouts.websocket_drain_grace,
        exit_grace: timeouts.exit_grace,
        loop_stall_timeout: timeouts.loop_stall,
        gil_stall_timeout: timeouts.gil_stall,
        start_timeout: timeouts.start,
        memory,
        cgroup: serve.and_then(serve::Mode::cgroup),
        env,
        shown_env,
        identity: None,
        sendfile_roots: muru_config::worker_root_paths(
            &resolved.sendfile_roots,
            &resolved.project,
            &resolved.places.provided(),
        ),
        sendfile_header: resolved.sendfile_header.clone(),
        owned_roots: Vec::new(),
    };

    // Section 11.8: under serve --log-format json, Python logging writes
    // its records as JSON too, unless the project names a format, so a
    // record and its exception reach a log collector as one object.

    if serve.is_some_and(|mode| mode.json) && spec.logging.format.is_none() {
        spec.logging.format = Some("json".to_owned());
    }

    Ok(spec)
}

/// A host's environment and the names of it whose values are shown.
type HostEnv = (Vec<(String, String)>, Vec<String>);

/// The environment of a run's host and workers for one of its releases,
/// `release` as the log names it, and the names of it whose values
/// `muructl debug inspect` shows. It is built as a daemon builds a
/// release's (issue 1055): the project's variables, their templates
/// resolved against what the processes start from with what Muru sets
/// over it, then by `commands::environment`, which puts the interpreter's
/// directory first on PATH, sets VIRTUAL_ENV for a virtual environment
/// and MURU_APP, MURU_RELEASE and MURU_RELEASE_DIR, gives the places
/// (issues 849 and 850) over what the project's variables say, and, when
/// the environment is clean (section 8.7.4), lays it all over the base,
/// which is then all the host has.
fn host_env(
    resolved: &Resolved,
    python: &Path,
    app: &str,
    release: &str,
) -> Result<HostEnv, String> {
    // Issue 1052: what the application's processes start from when the
    // environment is clean, which a template's ${env:NAME} sees.

    let base = resolved.serving.start.base();
    let places = resolved.places.variables();

    // MURU_RELEASE_DIR is a whole path whatever the run was given, as
    // the run names its project elsewhere.

    let source = resolved
        .project
        .canonicalize()
        .unwrap_or_else(|_| resolved.project.clone());

    let interpreter = muru_controller::commands::Interpreter {
        python,
        runtime: None,
        pycache: None,
        bytecode: None,
        base: base.as_deref(),
        places: &places,
    };
    let set =
        muru_controller::commands::environment(Vec::new(), &interpreter, app, release, &source);

    // Issue 1246: the templates name this release.

    let env = places::env_values(
        &resolved.env,
        &resolved.project,
        &resolved.places.clone().for_release(release),
        base.as_deref(),
        &set,
        &resolved.secrets,
    )?;

    let env: Vec<(String, String)> = env
        .into_iter()
        .filter(|(name, _)| {
            name != muru_controller::host::DEVELOPMENT_VARIABLE
                && name != muru_controller::host::WORKER_ID_VARIABLE
        })
        .collect();

    // A clean environment's values are shown by debug inspect, as a
    // daemon's base is.

    let mut shown_env: Vec<String> = resolved.env.keys().cloned().collect();

    if let Some(base) = &base {
        shown_env.extend(base.iter().map(|(name, _)| name.clone()));
    }

    let env = muru_controller::commands::environment(env, &interpreter, app, release, &source);

    Ok((env, shown_env))
}

/// The project's error pages and its override of Muru's own, checked and
/// loaded for the edge (section 4.12).
async fn error_policy(resolved: &Resolved) -> anyhow::Result<Arc<muru_edge::errors::ErrorPolicy>> {
    muru_config::check_error_pages(&resolved.error_pages, true)
        .map_err(|error| anyhow::anyhow!("[tool.muru] {error}"))?;

    if let Some(table) = &resolved.error_override {
        muru_config::check_error_override(table)
            .map_err(|error| anyhow::anyhow!("[tool.muru] {error}"))?;
    }

    let policy = muru_edge::errors::ErrorPolicy::load(
        "the project",
        &muru_controller::daemon::error_pages_message(
            &resolved.error_pages,
            Some(&resolved.project),
        ),
        resolved
            .error_override
            .as_ref()
            .map(muru_controller::daemon::error_override_message)
            .as_ref(),
    )
    .await
    .map_err(|error| anyhow::anyhow!("[tool.muru] {error}"))?;

    Ok(Arc::new(policy))
}

/// How the edge follows a response's redirect headers, as the project
/// says.
fn redirect_flags(resolved: &Resolved) -> muru_edge::routing::RedirectFlags {
    muru_edge::routing::RedirectFlags {
        accel_redirect: resolved.accel_redirect,
        cgi_local_redirect: resolved.cgi_local_redirect,
    }
}

/// The settings a run takes only as it starts, each its key and value,
/// for a reload to name those a changed settings file changed (issue
/// 783): the run table's, the interpreter and the limits on a request.
fn restart_only(args: &RunArgs, resolved: &Resolved) -> Vec<(String, String)> {
    let mut found = print_config::run_settings(args, resolved).section_values();
    found.push(("python".to_owned(), format!("{:?}", resolved.python)));
    found
}

/// The project's settings files a run reads, for a reload to tell a
/// change to one: the project file, muru.toml or pyproject.toml, and
/// the local file.
fn settings_files(project: &Path) -> Vec<PathBuf> {
    muru_config::PROJECT_FILES
        .iter()
        .chain([&muru_config::LOCAL_FILE])
        .map(|name| project.join(name))
        .collect()
}

/// What a reload after a change to a settings file starts the next
/// release with (issue 783): the settings read again, the host's spec
/// from them, and the edge's directories and error pages.
struct Reread {
    resolved: Resolved,
    spec: HostSpec,
    static_paths: Vec<muru_edge::routing::StaticPath>,
    errors: Arc<muru_edge::errors::ErrorPolicy>,
}

/// Read the project's settings again, as the run first read them, and
/// check what a release takes from them; the interpreter stays the one
/// `spec` runs, which only a build changes, and so does a detour's
/// release ID.
async fn reread(
    args: &RunArgs,
    serve: Option<&serve::Mode>,
    label: &str,
    release: &str,
    spec: &HostSpec,
    mounts: Option<&std::collections::BTreeMap<String, muru_config::Mount>>,
) -> anyhow::Result<Reread> {
    let mut resolved = resolve_for(args, serve)?;

    // Issue 907: a detour serving the serving release's mounts keeps them.

    if let Some(mounts) = mounts {
        resolved.mounts.clone_from(mounts);
    }

    if args.single {
        resolved.processes = 1;
        resolved.threads = 1;
    }

    let spec = HostSpec {
        release: spec.release.clone(),
        ..host_spec(
            args,
            &resolved,
            serve,
            label,
            release,
            spec.python.clone(),
            spec.pythonpath.clone(),
        )?
    };
    let static_paths = static_paths(&resolved)?;
    let errors = error_policy(&resolved).await?;

    Ok(Reread {
        resolved,
        spec,
        static_paths,
        errors,
    })
}

/// The line naming what a changed settings file changed that only a
/// restart applies, as `pyproject.toml changed port; restart the run for
/// it to take effect`; none when it changed nothing of the kind.
/// `started` is what those settings were as the run started and `last`
/// what the last reload read of them (issue 839), so a change still
/// waiting for a restart is not named again, nor blamed on another file.
fn restart_line(
    args: &RunArgs,
    paths: &[PathBuf],
    started: &[(String, String)],
    last: &[(String, String)],
    next: &Resolved,
) -> Option<String> {
    let changed = restart_changes(started, last, &restart_only(args, next));

    if changed.is_empty() {
        return None;
    }

    let settings = settings_files(&next.project);
    let files: Vec<String> = paths
        .iter()
        .filter(|path| is_settings_file(std::slice::from_ref(path), &settings))
        .filter_map(|path| Some(path.file_name()?.to_string_lossy().into_owned()))
        .collect();
    let them = if changed.len() == 1 { "it" } else { "them" };

    Some(format!(
        "{} changed {}; restart the run for {them} to take effect",
        and_list(&files),
        and_list(&changed)
    ))
}

/// The restart-only settings `now` has changed since the `last` reload
/// read them, leaving out one changed back to the value the run
/// `started` with, which needs no restart.
fn restart_changes(
    started: &[(String, String)],
    last: &[(String, String)],
    now: &[(String, String)],
) -> Vec<String> {
    now.iter()
        .filter(|setting| !last.contains(setting) && !started.contains(setting))
        .map(|(key, _)| key.clone())
        .collect()
}

/// Items in a sentence: `a`, `a and b`, `a, b and c`.
fn and_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// Whether one of `paths` is one of the settings `files`, compared as
/// the same file whichever way each was named.
fn is_settings_file(paths: &[PathBuf], files: &[PathBuf]) -> bool {
    let same = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let files: Vec<PathBuf> = files.iter().map(|file| same(file)).collect();

    paths.iter().any(|path| files.contains(&same(path)))
}

/// Serve as `muructl run` does, or as `muructl serve` with `serve`
/// (section 13.9): production behaviors, one run directory, no
/// installs, the admin port, and every line on standard output.
/// `serve_settings` is what serve's own layers set, for the settings the
/// admin socket answers with.
async fn run_with(
    args: RunArgs,
    serve: Option<serve::Mode>,
    serve_settings: Option<print_config::Serve>,
    detour: Option<detour::Mode>,
) -> anyhow::Result<()> {
    let mut resolved = resolve_for(&args, serve.as_ref())?;
    muru_common::log::show_timestamps(resolved.serving.timestamps);

    if let Some(mode) = &serve {
        muru_common::log::one_stream(true);
        muru_common::log::json_lines(mode.json);
    }

    let development = !args.public;

    if !args.bind.ip.is_loopback() && development {
        anyhow::bail!(
            "muructl run serves loopback addresses only, because it is development mode: error \
             pages show tracebacks and no releases are kept. --public serves {} with those \
             behaviors off, but production is the daemon's job (muructl daemon start)",
            args.bind.ip
        );
    }

    anyhow::ensure!(resolved.processes >= 1, "--processes must be at least 1");
    anyhow::ensure!(resolved.threads >= 1, "--threads must be at least 1");
    anyhow::ensure!(
        resolved.sync_threads >= 1,
        "--sync-threads must be at least 1"
    );
    anyhow::ensure!(
        resolved.concurrency >= 1,
        "--concurrency must be at least 1"
    );

    // The stop signals are caught before the host starts, so that a Ctrl-C
    // or SIGTERM arriving while the workers are coming up stops the run in
    // order instead of killing muructl and leaving the host to notice.

    let mut interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
        .context("installing the SIGINT handler")?;
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .context("installing the SIGTERM handler")?;

    if args.single {
        resolved.processes = 1;
        resolved.threads = 1;
    }

    // The settings in force with where each came from, which the admin
    // socket gives a command that asks for the effective configuration.

    let settings = Arc::new(std::sync::RwLock::new(match serve_settings {
        Some(serve) => print_config::serve_settings(&args, &resolved, serve),
        None => print_config::run_settings(&args, &resolved),
    }));

    // Issue 783: what only a restart applies, as the run starts, for a
    // reload after a settings file changed to name what it cannot apply;
    // and as the last such reload read it (issue 839).

    let restart_settings = restart_only(&args, &resolved);
    let mut restart_read = restart_settings.clone();

    // The interpreter is found as the run would find it, so that one the
    // run could not use is refused here with the same words.

    if args.print_config {
        let python = interpreter(&args, &resolved, false)?;

        let report = if detour.is_some() {
            print_config::for_detour(&args, &resolved, &python.describe())
        } else {
            print_config::for_run(&args, &resolved, &python.describe())
        };

        print!("{report}");
        return Ok(());
    }

    // Section 13.12: a detour has no listener, certificate or hosts of
    // its own, and the daemon's edge compresses; the run table's keys for
    // those are not used, and never refused.

    if detour.is_some() {
        resolved.serving.for_detour();
    }

    if let Some(source) = &resolved.source {
        muru_common::muru_println!("using [tool.muru] from {}", source.display());
    }

    if let Some(note) = passed_over_note(&resolved.project) {
        muru_common::muru_println!("{note}");
    }

    // Section 4.6: a limit the project asks for that a cap lowers is
    // said as the run starts, with what raises the cap.

    let mut lowered = lowered_requests(&args, &resolved, serve.is_some());

    for line in &lowered {
        muru_common::muru_println!("warning: {line}");
    }

    // Section 4.14 (issue 1172): a class a level above replaces, and a
    // class a group or a requests rule names that nothing defines, are
    // said as the run starts. The edge gets the rules, and a task reads
    // their list files again when one changes.

    // Issue 1185: where each secret's value comes from is said as the
    // run starts, and one with no value refuses the start.

    for line in &resolved.secret_lines {
        match line {
            Ok(line) => muru_common::muru_println!("{line}"),
            Err(error) => anyhow::bail!("{error}"),
        }
    }

    if let Some(line) = &resolved.revision_unknown {
        muru_common::muru_println!("note: {line}");
    }

    let mut class_lines = class_report(&resolved);
    let mut filter_lines = resolved.filters.report(&resolved.serving);

    for line in class_lines.iter().chain(&filter_lines) {
        muru_common::muru_println!("{line}");
    }

    let class_policies = Arc::new(std::sync::Mutex::new(
        muru_controller::clients::ClientPolicies::scoped(resolved.classes.classes.clone())
            .map_err(|error| anyhow::anyhow!("{error}"))?,
    ));
    let client_classes = muru_edge::classify::Scoped::new(
        &class_policies
            .lock()
            .expect("classes poisoned")
            .classes_message,
    )
    .map_err(|error| anyhow::anyhow!("{error}"))?;

    // The application's name, as the edge labels it and muru.context()
    // reports it, so a command the log names works as it is.

    let label = match &args.name {
        Some(name) if muru_config::valid_name(name) => name.clone(),
        Some(name) => anyhow::bail!(
            "{name:?} is not a valid application name: lowercase letters, digits and hyphens, up \
             to 63 characters"
        ),
        None => app_name(&resolved.project, &resolved.entrypoint),
    };

    // Every flag and setting is checked before anything is built or
    // provisioned, so a mistake in one is reported as itself rather than
    // as whatever provisioning met first, such as a runtime library that
    // cannot be fetched while offline. Certificates are sorted out here
    // too, so a bad --tls-cert or an unwritable certificate store fails
    // with nothing to clean up.

    let tls = tls(&args, &resolved.serving, &resolved.project, &label)?;

    // Section 13.17: a tunnel whose agent is not installed stops the run
    // here, before anything is built.

    if args.tunnel {
        anyhow::ensure!(
            serve.is_none() && detour.is_none(),
            "--tunnel is muructl run's alone"
        );
        run_tunnel::find(&resolved.serving.tunnel, &resolved.project)?;
    }

    // Section 13.18: and so does a serve whose tunnel cannot run, its
    // agent not installed or its token not where the table says.

    if let Some(planned) = serve.as_ref().and_then(|mode| mode.tunnel.as_ref()) {
        planned.check(&resolved.project)?;
    }

    let access_log_file = resolved
        .serving
        .access_log_file
        .as_ref()
        .map(|file| resolved.project.join(file));
    let access_log = access_log_config(
        &resolved.serving.access_log,
        &resolved.serving.access_log_exclude,
        resolved.serving.project_lists,
        access_log_file.as_deref(),
        resolved.serving.access_log_query,
        resolved.serving.request_cpu,
    )?;
    let timeouts = worker_timeouts(&args.timeouts, resolved.timeouts.as_ref())?;
    let requests_budget = timeouts.shutdown + timeouts.websocket_drain_grace;
    let stop_budget = requests_budget + timeouts.exit_grace;

    // Section 2.1: the process says what it serves, as `muru run APP` or
    // `muru serve APP`.

    let (title, short) = match (&serve, &detour) {
        (Some(_), _) => (format!("muru serve {label}"), "muru-serve"),
        (None, Some(_)) => (format!("muru detour {label}"), "muru-detour"),
        (None, None) => (format!("muru run {label}"), "muru-run"),
    };

    muru_common::title::set(&title, short);

    // The settings a release takes are checked here, with the others, and
    // built again from the settings read afresh at each reload (issue 783).

    host_spec(
        &args,
        &resolved,
        serve.as_ref(),
        &label,
        "r1",
        PathBuf::new(),
        None,
    )?;

    // The reload watch is made here, so a pattern that does not parse is
    // refused with the other settings. Includes add to the default and
    // excludes win over includes, so a run that watches templates alone
    // excludes **/*.py rather than losing it by naming a pattern.

    let mut include = vec![RELOAD_INCLUDE.to_owned()];
    include.extend(resolved.serving.reload_include.iter().cloned());

    let reload_watch = if resolved.serving.reload {
        let directories = if resolved.serving.reload_dirs.is_empty() {
            vec![resolved.project.clone()]
        } else {
            resolved
                .serving
                .reload_dirs
                .iter()
                .map(|directory| resolved.project.join(directory))
                .collect()
        };
        let directories: Vec<PathBuf> = directories
            .into_iter()
            .map(|directory| directory.canonicalize().unwrap_or(directory))
            .collect();

        // The lock, the manifest and uv's pin, and the settings files
        // (issue 783), are watched whatever the patterns say.

        let mut files: Vec<PathBuf> = muru_provision::build::TRIGGER_FILES
            .iter()
            .map(|name| resolved.project.join(name))
            .collect();

        for file in settings_files(&resolved.project) {
            if !files.contains(&file) {
                files.push(file);
            }
        }

        Some(Watch::new(directories, &include, &resolved.serving.reload_exclude)?.with_files(files))
    } else {
        None
    };

    // Issues 849 and 850: serve's data directory is a volume it is given;
    // what is missing of the places is made, as the daemon makes them,
    // serve's group-writable since it runs under an arbitrary user with
    // group 0 (section 13.9), all but serve's static directory, which is
    // the image's (issue 1102).

    if serve.is_some() {
        places::check_volume(&resolved.places)?;
    }

    // Section 13.12: a detour with --app-data uses the daemon's, which
    // the daemon says when the detour opens.

    if !detour.as_ref().is_some_and(|mode| mode.app_data) {
        places::make(
            &resolved.places,
            if serve.is_some() {
                0o770
            } else {
                muru_controller::places::DATA_MODE
            },
            serve.is_none(),
        )?;
    }

    // Section 4.9: the application's own directories of files, under
    // the project, each checked to exist before anything starts.

    let mut static_paths = static_paths(&resolved)?;

    // Section 4.12: the project's error pages, with files under it.

    let mut error_policy = error_policy(&resolved).await?;

    // Section 8.2: run is build under the build mode, then serve. A
    // project with a lock and no environment is built once; an existing
    // one is used as it is, and said to be behind the lock when it is.

    let when = provision::effective_when(
        args.build.as_deref(),
        resolved.local_build_when,
        resolved.build.as_ref(),
        development,
    )?;
    let built = provision::prepare(
        &resolved.project,
        when,
        args.python.as_deref(),
        resolved.python.as_deref(),
        development,
    )
    .await?;

    // Section 8.1: the interpreter, said when something other than the
    // flag or an environment chose it, since those are what the developer
    // expects.

    let python = interpreter(&args, &resolved, built)?;

    if !matches!(
        python.chosen,
        muru_provision::Chosen::Path(_)
            | muru_provision::Chosen::ActiveVirtualenv
            | muru_provision::Chosen::ProjectVirtualenv
    ) {
        match &serve {
            Some(mode) => muru_common::muru_println!("{}", mode.interpreter(&python)),
            None => muru_common::muru_println!("{}", python.describe()),
        }
    }

    // Section 8.3: the runtime library, from the environment when it
    // matches, else the user cache, else fetched once; said on the
    // terminal, with the warning when a mismatched copy has to do.

    let library = match &serve {
        Some(mode) => serve::runtime_library(&python, &mode.runtime_dir)?,
        None => provision::runtime(&python.probe).await?,
    };

    for note in &library.notes {
        muru_common::muru_println!("{note}");
    }

    // Issue 1105: serve's line says what named the runtime directory it
    // took the library from, a setting or the build record.

    match serve
        .as_ref()
        .and_then(|mode| mode.runtime_dir_from.as_ref())
    {
        Some(from) if library.pythonpath.is_some() => {
            muru_common::muru_println!("{} (from {from})", library.describe());
        }
        _ => muru_common::muru_println!("{}", library.describe()),
    }

    // Section 13.1: the local file is said once, and so is a .gitignore
    // that would let it be committed.

    if let Some(local) = &resolved.serving.local {
        muru_common::muru_println!("using [run] from {}", local.display());

        if !gitignore_covers(&resolved.project, muru_config::LOCAL_FILE) {
            muru_common::muru_println!(
                "{} is not covered by the project's .gitignore; add it, since the file is for this machine alone",
                muru_config::LOCAL_FILE
            );
        }
    }

    // Section 13.8: the run registers in the instance registry before
    // anything starts, so whatever it starts carries its ID. A run's own
    // directory under the run directory, named by the ID, holds its admin
    // socket and its releases' run directories, and nothing is written
    // into the project.

    if let Some(mode) = &serve {
        serve::make_run_dir(&mode.run_dir)?;
    }

    let runtime = muru_controller::locations::Locations::resolve(&Default::default())
        .run
        .path;
    let project = resolved
        .project
        .canonicalize()
        .unwrap_or_else(|_| resolved.project.clone());
    let (planned_http, planned_https) = addresses(&args, &resolved.serving);

    // Section 13.9: a serve process told to listen on a Unix socket is
    // named by it wherever its listener is named, as `unix:` and the
    // socket's path.

    let serve_socket: Option<muru_edge::Address> = serve
        .as_ref()
        .and_then(|mode| mode.listen_socket.as_ref())
        .map(|file| muru_edge::Address::Unix(file.path.clone()));

    let planned = match &serve_socket {
        Some(address) => vec![muru_controller::registry::Listener {
            name: "http".to_owned(),
            configured: address.to_string(),
            bound: None,
            tls: false,
        }],
        None => {
            run_admin::configured_listeners(planned_http, tls.is_some().then_some(planned_https))
        }
    };

    let registered = match &serve {
        Some(mode) => run_admin::Registration::for_serve(
            &mode.run_dir.join(serve::ADMIN_SOCKET),
            &label,
            &project,
            planned,
        ),
        None if detour.is_some() => run_admin::Registration::for_detour(&runtime, &label, &project),
        None => run_admin::Registration::for_run(
            &runtime,
            &label,
            &project,
            planned,
            &resolved.serving.hosts,
        ),
    };

    let registration = match registered {
        Ok(registration) => Some(registration),
        Err(error) => {
            muru_common::muru_println!("no admin socket: {error:#}");
            None
        }
    };

    // Section 13.10: what the run starts says it belongs to this instance.

    if let Some(registration) = &registration {
        muru_controller::instance::set(registration.id, &registration.tag());
    }

    let run_dir = match (&serve, registration.as_ref().and_then(|r| r.directory())) {
        (Some(mode), _) => mode.run_dir.join("release"),
        (None, Some(directory)) => directory.to_path_buf(),
        (None, None) => std::env::temp_dir().join(format!("muru-{}", std::process::id())),
    };

    std::fs::create_dir_all(&run_dir).with_context(|| format!("creating {}", run_dir.display()))?;

    if serve.is_some() {
        serve::group_writable(&run_dir, 0o770);
    }

    // Section 13.8 (issue 948): each host's sockets go in a directory
    // named by its number under the run's own, and its regular files in
    // the directory of the same number under the run's files, which are
    // in the user state location. A serve keeps both in its run
    // directory, which is the container's and is not cleaned by age.

    let files_dir = match (&serve, registration.as_ref().and_then(|r| r.files())) {
        (None, Some(files)) => files.to_path_buf(),
        _ => run_dir.clone(),
    };

    let host_dirs = |release: u32| {
        muru_controller::locations::HostDirs::numbered(&run_dir, &files_dir, release.into())
    };

    if let Err(message) = muru_controller::locations::check_socket_room(&run_dir) {
        drop(registration);
        let _ = std::fs::remove_dir_all(&run_dir);
        anyhow::bail!(message);
    }

    // Section 13.12: the detour's socket is bound and the detour opened
    // before the host starts, so a refusal ends the run with the daemon's
    // reason and nothing started, and the daemon's host names and data
    // directory are known to what starts.

    // Issue 907: with --mounts release, the serving release's mounts,
    // which a settings file read again on reload does not replace.

    let mut release_mounts = None;

    let detour_opened = match &detour {
        Some(mode) => {
            let (listener, socket) = detour::bind(&run_dir)?;
            let instance_id = registration
                .as_ref()
                .map(|registration| registration.id.to_string())
                .unwrap_or_default();

            let paths = match detour::scope(mode, &resolved.mounts).await {
                Ok(paths) => paths,
                Err(error) => {
                    drop(registration);
                    let _ = std::fs::remove_dir_all(&run_dir);
                    return Err(error);
                }
            };

            let request = detour::request(mode, &socket, &instance_id, &project, paths);

            let (stream, opened) = match detour::open(&mode.daemon, &request).await {
                Ok(open) => open,
                Err(error) => {
                    drop(registration);
                    let _ = std::fs::remove_dir_all(&run_dir);
                    return Err(error);
                }
            };

            // Issue 907: the mounts the detour serves with, the checkout's
            // compared with the serving release's, or the release's.

            detour::settle_mounts(mode, &opened, &mut resolved.mounts);

            if mode.mounts == detour::MountsFrom::Release {
                if let Err(error) = muru_controller::config::check_groups_and_mounts(
                    &resolved.groups,
                    &resolved.mounts,
                ) {
                    drop(registration);
                    let _ = std::fs::remove_dir_all(&run_dir);
                    anyhow::bail!(
                        "the serving release's mounts do not fit this checkout's worker groups: \
                         {error}"
                    );
                }

                release_mounts = Some(resolved.mounts.clone());
            }

            if mode.app_data {
                resolved.places.data = Some(muru_config::places::DataDirs {
                    data: PathBuf::from(&opened.data_dir),
                    media: PathBuf::from(&opened.media_dir),
                    uploads: PathBuf::from(&opened.uploads_dir),
                });
                places::make(&resolved.places, muru_controller::places::DATA_MODE, true)?;
            }

            Some((listener, stream, opened, request))
        }
        None => None,
    };

    // Issue 1055: the release as MURU_RELEASE names it. A detour's is the
    // ID the daemon gave it when it opened, before anything started,
    // which the daemon's logs and listings name it by; a run's is rN, as
    // its log names each.

    let detour_release = match &detour_opened {
        Some((_, _, opened, _)) => match opened.detour.as_ref() {
            Some(detour) if !detour.release.is_empty() => Some(detour.release.clone()),
            _ => anyhow::bail!("the daemon opened the detour without naming its release"),
        },
        None => None,
    };

    let release_name = |number: u32| run_admin::release_name(detour_release.as_deref(), number);

    let mut spec = host_spec(
        &args,
        &resolved,
        serve.as_ref(),
        &label,
        &release_name(1),
        python.python.clone(),
        library.pythonpath.clone(),
    )?;

    // Issue 1107: a detour's host gives muru.context() the detour's ID
    // as MURU_RELEASE does, through every reload; a run's each rN.

    spec.release.clone_from(&detour_release);

    // Section 9.12: what the application is served with, which a command
    // of the project run through the admin socket runs with too.

    let mut served_env = spec.env.clone();

    if spec.development {
        served_env.push((
            muru_controller::host::DEVELOPMENT_VARIABLE.to_owned(),
            "1".to_owned(),
        ));
    }

    let served = Arc::new(run_admin::Served {
        interpreter: std::sync::Mutex::new((spec.python.clone(), spec.pythonpath.clone())),
        tunnel_url: std::sync::Mutex::new(None),
        env: served_env,
        base: resolved.serving.start.base(),
        secrets: Arc::clone(&resolved.secrets),
    });

    // Section 9.17: the project's services, which this process
    // supervises since there is no daemon to.

    let services: run_services::Shared = Arc::new(tokio::sync::Mutex::new(
        run_services::RunServices::new(&run_dir, &resolved.serving.services),
    ));

    let logs = Logs::default();
    let mut group_tables = resolved.groups.clone();
    let mut mounts = mount_paths(&resolved);
    let mut redirect_flags = redirect_flags(&resolved);

    // Section 13.9: the admin port and the probe socket answer while the
    // application loads, the startup and readiness probes failing until
    // it is served.

    // Section 4.11 (issue 1151): where the edge stores the uploads a
    // rule of the project has it receive. A serve spools in its run
    // directory. A development run spools beside its hosts' regular
    // files, in the user state location, which is on disk where its
    // sockets' directory may be held in memory.

    let spool_dir = match &serve {
        Some(mode) => mode.run_dir.join("spool"),
        None => files_dir.join("spool"),
    };

    // Section 11.1 (issue 1261): what the metrics say of the file
    // systems the run writes to and, under serve, of the cgroup, from
    // the limits the memory check keeps. One value for the admin
    // socket, the serve's admin port and the dashboard.

    let system = run_admin::SystemSamples::new(
        status_dirs(
            &run_dir,
            serve.is_none().then_some(files_dir.as_path()),
            &spool_dir,
            resolved.places.data.as_ref(),
        ),
        Arc::clone(&services),
        serve_limits::SharedReport::default(),
    );

    let health = match &serve {
        Some(mode) => {
            let health =
                serve_admin::Health::new(mode.min_ready, mode.admin_status, Arc::clone(&system));

            if let Some(address) = mode.admin_listen {
                let bound = serve_admin::listen(address, std::sync::Arc::clone(&health)).await?;
                muru_common::muru_println!("admin port on http://{bound}/");
            }

            serve_admin::listen_unix(
                &mode.run_dir.join(serve::PROBE_SOCKET),
                std::sync::Arc::clone(&health),
            )?;
            Some(health)
        }
        None => None,
    };

    // Section 13.1: the events the hosts raise, kept for muructl events.

    let run_events = Arc::new(run_admin::RunEvents::default());

    // Section 13.9: under serve, each group's configured policy scales
    // it. A required group's readiness must not wait on workers its
    // policy may scale in.

    let scaling = match &serve {
        Some(mode) => {
            let policies = muru_controller::config::resolve_scalings(
                resolved.scaling.as_ref(),
                &resolved.groups,
                resolved.processes as u32,
            )
            .map_err(|error| anyhow::anyhow!("[tool.muru] {error}"))?;
            let scaling = serve_scaling::Scaling::new(
                &label,
                "r1",
                &spec,
                policies,
                resolved.interface,
                mode.limits.clone(),
            );

            for (group, fewest) in scaling.fewest_workers() {
                anyhow::ensure!(
                    mode.min_ready <= fewest as usize,
                    "--min-ready {} is more than the {fewest} workers group {group}'s scaling \
                     policy may scale it in to",
                    mode.min_ready
                );
            }

            Some(Arc::new(std::sync::Mutex::new(scaling)))
        }
        None => None,
    };

    // Issue 750: the dashboard's address is bound before anything starts,
    // so a run that cannot have its dashboard stops at once, as it does
    // when its HTTP port is taken, rather than leaving the browser and the
    // toolbar's links on whatever holds the address.

    let dashboard = match resolved.serving.dashboard.as_deref() {
        Some("off") => None,
        Some(address) => Some(address.to_owned()),
        None if development => Some("127.0.0.1:8081".to_owned()),
        None => None,
    };

    let dashboard_listener = match &dashboard {
        Some(address) => Some(
            dashboard::bind(address)
                .await
                .map_err(|error| explain_dashboard_error(error, address))?,
        ),
        None => None,
    };

    // Section 13.17: the tunnel starts before the workers, which are
    // given its address, and its listener is bound before the tunnel's
    // agent is told of it. The gate makes the order safe: nothing is
    // served through the tunnel until the edge runs, and then only to
    // whoever the gate lets in. A tunnel that does not come up ends the
    // run, since the workers would start without the address they were
    // promised.

    let tunnel_grace = requests_budget.min(muru_controller::shutdown::DEFAULT_BUDGET);
    let mut tunnel: Option<run_tunnel::RunTunnel> = None;
    let mut tunnel_listener = None;

    if args.tunnel {
        let table = &resolved.serving.tunnel;
        let gate = run_tunnel::gate(table);
        let listener = run_tunnel::bind()?;
        let origin = listener.local_addr()?;
        muru_common::muru_println!("starting the tunnel");

        // Issue 1329: with the toolbar on, an open tunnel gives entry
        // links too, since only a browser that entered gets the toolbar.

        let toolbar = development && serve.is_none() && resolved.serving.toolbar;

        let started = run_tunnel::RunTunnel::start(
            table,
            &project,
            origin,
            tunnel_grace,
            Arc::clone(&gate),
            toolbar,
        )
        .await;

        // A stop while the tunnel comes up stops the run then.

        let up = match started {
            Ok(mut started) => {
                let up = tokio::select! {
                    up = started.wait_up() => Some(up),
                    _ = interrupt.recv() => None,
                    _ = terminate.recv() => None,
                };

                match up {
                    Some(Ok(url)) => Ok((started, url)),
                    Some(Err(error)) => {
                        stop_tunnel(Some(started), tunnel_grace).await;
                        Err(Some(error))
                    }
                    None => {
                        stop_tunnel(Some(started), tunnel_grace).await;
                        Err(None)
                    }
                }
            }
            Err(error) => Err(Some(error)),
        };

        match up {
            Ok((started, url)) => {
                run_events.record(
                    muru_controller::tunnel::UP_EVENT,
                    &label,
                    "info",
                    &format!("the tunnel is up at {url}"),
                );
                run_tunnel::set_env(&mut spec.env, Some(&url));
                served.set_tunnel_url(Some(url));
                tunnel = Some(started);
                tunnel_listener = Some(muru_edge::TunnelListener {
                    name: muru_edge::tunnel::LISTENER.to_owned(),
                    listener: Arc::new(muru_edge::Socket::Tcp(listener)),
                    gate: Some(gate),
                });
            }
            Err(failed) => {
                let _ = std::fs::remove_dir_all(&run_dir);

                return match failed {
                    Some(error) => Err(anyhow::anyhow!("--tunnel: {error}")),
                    None => Ok(()),
                };
            }
        }
    }

    let tunnel_view = tunnel.as_ref().map(run_tunnel::RunTunnel::view);

    // Section 13.18: a serve's named tunnel has a socket of its own in
    // the run directory, which the edge serves as the listener
    // `cloudflared` with no gate. Its agent is not started yet: it waits
    // until the application is ready, so the tunnel brings no request
    // the edge cannot answer. A tunnel that is required holds readiness
    // from the first probe.

    let mut serve_tunnel: Option<serve_tunnel::ServeTunnel> = None;

    if let Some(mode) = &serve
        && let Some(planned) = &mode.tunnel
    {
        let listener = planned.bind()?;
        tunnel_listener = Some(muru_edge::TunnelListener {
            name: muru_config::TUNNEL_NAME.to_owned(),
            listener: Arc::new(muru_edge::Socket::Unix(listener)),
            gate: None,
        });

        let grace = mode
            .shutdown
            .budget
            .saturating_sub(muru_controller::shutdown::EDGE_RESERVE)
            .max(Duration::from_secs(1));
        let running = serve_tunnel::ServeTunnel::new(planned.clone(), &resolved.project, grace);

        if running.required()
            && let Some(health) = &health
        {
            health.tunnel(false);
        }

        muru_common::muru_println!(
            "tunnel on unix:{}; its agent is started once the application is ready",
            planned.socket.display()
        );
        serve_tunnel = Some(running);
    }

    let named_tunnel = serve_tunnel.as_ref().map(serve_tunnel::ServeTunnel::shared);

    let started = HostProcess::start(
        &spec,
        &host_dirs(1),
        1,
        &logs,
        relay_watcher(&label, "r1", &run_events),
    );

    let mut current = match started {
        Ok(current) => current,
        Err(error) => {
            stop_tunnel(tunnel.take(), tunnel_grace).await;
            return Err(error);
        }
    };

    // Issue 673: a stop while the workers come up, the application still
    // loading, stops the run then rather than once they are ready.

    let started = tokio::select! {
        ready = current.wait_ready(spec.ready_timeout()) => Some(ready),
        _ = interrupt.recv() => None,
        _ = terminate.recv() => None,
    };

    match started {
        Some(Ok(())) => {}
        Some(Err(error)) => {
            stop_tunnel(tunnel.take(), tunnel_grace).await;
            current.stop(stop_budget).await;
            let _ = std::fs::remove_dir_all(&run_dir);
            return Err(error);
        }
        None => {
            stop_tunnel(tunnel.take(), tunnel_grace).await;
            current.stop(stop_budget).await;
            let _ = std::fs::remove_dir_all(&run_dir);
            return Ok(());
        }
    }

    let (control, mut host_messages) = host_control(&current).await;

    // Section 11.7: the host's control connection is shared with the
    // admin socket, which asks the workers things through it.

    let host_link: SharedHostLink = Arc::new(std::sync::Mutex::new(HostLink::default()));

    host_link
        .lock()
        .expect("host link poisoned")
        .attach(control);

    let (http_address, https_address) = addresses(&args, &resolved.serving);

    // Section 13.1: a development run listens on loopback, so a
    // forwarding header can only come from a proxy on this machine, which
    // is trusted without setup; muructl serve trusts the proxies it is
    // told to (section 13.9).

    let trust = match (&serve, &detour) {
        (Some(mode), _) => mode.trust.clone(),
        (None, Some(_)) => muru_edge::proxy::Trust::detour(),
        (None, None) => muru_edge::proxy::Trust::loopback(),
    };

    let spool_quota = match &serve {
        Some(mode) => mode.spool_quota,
        None => args.spool_quota.unwrap_or(serve::DEFAULT_SPOOL_QUOTA),
    };

    let spool = Some(
        muru_edge::uploads::Spool::new(spool_dir.clone(), Some(spool_quota))
            .with_context(|| format!("creating {}", spool_dir.display()))?,
    );

    // Section 11.7: a development run keeps a record of each request,
    // for the dashboard and the admin socket as well as the edge.

    let recorder = development.then(|| Arc::new(muru_edge::recorder::Recorder::default()));

    // Section 6.18: the import reports of the run's last few loads.

    let import_reports = Arc::new(run_admin::ImportReports::default());

    let edge_config = muru_edge::Config {
        listen: http_address,
        app: label.clone(),
        release: "r1".to_owned(),
        sockets: current.default_sockets(),
        groups: group_sockets(&current, &resolved.groups, resolved.max_queued_requests),
        mounts: mounts.clone(),
        static_dirs: static_paths.clone(),
        requests: resolved.requests.clone(),
        rewrite: resolved.rewrite.clone(),
        client_classes: Arc::clone(&client_classes),
        asked: served_limits(&resolved.served),
        max_queued_requests: resolved.max_queued_requests,
        accel_redirect: resolved.accel_redirect,
        cgi_local_redirect: resolved.cgi_local_redirect,
        grpc_web_origins: resolved.grpc_web_origins.clone(),
        errors: Arc::clone(&error_policy),
        development,
        occasions: args.easter_egg.unwrap_or_default(),
        access_log,
        limits: limits(&args, &resolved, serve.is_some()),
        compression: if resolved.serving.compression {
            muru_edge::compression::Compression::default()
        } else {
            muru_edge::compression::Compression::off()
        },
        trust,
        https: tls.as_ref().map(|tls| tls.https.clone()),
        spool: spool.clone(),
        rate_buckets: None,
        recorder: recorder.clone(),
        tunnel: tunnel_listener,
    };

    // Section 13.12: a detour's edge serves its socket alone, which was
    // bound before the host started.

    let (detour_socket, detour_held) = match detour_opened {
        Some((listener, stream, opened, request)) => {
            (Some(listener), Some((stream, opened, request)))
        }
        None => (None, None),
    };

    // Section 13.9: serve binds its Unix socket as the daemon binds a
    // listener's, a file a container that restarted left being removed
    // when nothing answers on it, and serves it through the same code as
    // a detour's.

    let serve_listener = serve
        .as_ref()
        .and_then(|mode| mode.listen_socket.as_ref())
        .map(|file| {
            muru_controller::listen::bind(file, None).map_err(|error| {
                anyhow::anyhow!("cannot listen on unix:{}: {error}", file.path.display())
            })
        });

    let bound = match (detour_socket, serve_listener) {
        (Some(listener), _) => muru_edge::Edge::bind_unix(edge_config, listener, true).await,
        (None, Some(Ok(listener))) => {
            muru_edge::Edge::bind_unix(edge_config, listener, false).await
        }
        (None, Some(Err(error))) => Err(error),
        (None, None) => muru_edge::Edge::bind(edge_config).await,
    };

    watch_class_lists(Arc::clone(&class_policies), Arc::clone(&client_classes));

    let edge = match bound {
        Ok(edge) => edge,
        Err(error) => {
            stop_tunnel(tunnel.take(), tunnel_grace).await;
            current.stop(stop_budget).await;
            let _ = std::fs::remove_dir_all(&run_dir);
            return Err(explain_bind_error(error, https_address));
        }
    };

    let written = edge.access_log();

    // Section 11.2: the log's lists and the readers of requests find the
    // filters every level defines, which a release brings with it.

    let filters = Arc::new(run_filters::InForce::new(
        edge.access_log(),
        &label,
        &resolved.serving,
    ));
    filters.put("r1", &resolved.filters);

    // Section 11.3: SIGUSR1 opens the access log file again by name, as
    // the edge process does, after something has renamed it; without a
    // file it does nothing, rather than end the run.

    let reopened = edge.access_log();
    let mut reopen = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::user_defined1())?;
    tokio::spawn(async move {
        while reopen.recv().await.is_some() {
            if let Err(error) = run_admin::reopen_access_log(Arc::clone(&reopened)).await {
                muru_common::muru_eprintln!("could not reopen the access log: {error}");
            }
        }
    });

    let addresses = match (edge.https_addr(), &detour_held) {
        (_, Some((_, opened, _))) => format!(
            "detour {} of the daemon at {}",
            detour::name(opened),
            detour
                .as_ref()
                .map_or_else(String::new, |mode| mode.daemon.display().to_string())
        ),
        (Some(https), _) if resolved.serving.https_only => {
            format!(
                "https://{https} (http://{} redirects to it)",
                edge.local_addr()
            )
        }
        (Some(https), _) => format!("http://{} and https://{https}", edge.local_addr()),
        (None, _) => match &serve_socket {
            Some(socket) => socket.to_string(),
            None => format!("http://{}", edge.local_addr()),
        },
    };

    // The addresses the edge serves, as a listener is named.

    let serving_on: Vec<muru_edge::Address> = match (&detour, &serve_socket) {
        (Some(_), _) => Vec::new(),
        (None, Some(socket)) => vec![socket.clone()],
        (None, None) => std::iter::once(edge.local_addr())
            .chain(edge.https_addr())
            .map(muru_edge::Address::from)
            .collect(),
    };

    // The workers said in HELLO what they are and how much they take at
    // once, which is also what the edge dispatches by. Each named group
    // and mount gets a line of its own.

    let pools = edge.pools().current().default_pools();
    let capacity_of = |group: &str, threads: usize| {
        let pool = pools.iter().find(|(name, _)| name == group);
        capacity(
            pool.and_then(|(_, pool)| pool.workers().first().cloned()),
            threads,
        )
    };

    muru_common::muru_println!(
        "serving {} on {addresses} with {}",
        resolved.entrypoint,
        workers(
            resolved.processes,
            &capacity_of(muru_edge::routing::DEFAULT_GROUP, resolved.threads)
        )
    );

    for (name, group) in &resolved.groups {
        muru_common::muru_println!(
            "group {name} serves {} with {}{}",
            group_serves(group),
            workers(
                group.processes.unwrap_or(resolved.processes),
                &capacity_of(name, group.threads.unwrap_or(resolved.threads))
            ),
            if group.optional == Some(true) {
                ", optional"
            } else {
                ""
            }
        );
    }

    for (name, mount) in &resolved.mounts {
        muru_common::muru_println!("mount {name} {}", mount_serves(mount));
    }

    for line in places::lines(&resolved.places) {
        muru_common::muru_println!("{line}");
    }

    // Issue 1052: a clean environment is said, with how much was passed.

    if let Some(line) = resolved.serving.start.line() {
        muru_common::muru_println!("{line}");
    }

    for entry in &static_paths {
        let root = entry.route.root.path();

        // A directory Muru provides that is empty, such as the static
        // directory before collectstatic fills it, has its requests reach
        // the application until something is put there.

        let empty = if places::is_empty(root) {
            ", empty for now: its requests reach the application until files are put there"
        } else {
            ""
        };

        muru_common::muru_println!(
            "static {}/ from {}{empty}",
            entry.prefix.trim_end_matches('/'),
            root.display()
        );
    }

    // Section 9.12 (issue 268): schedules are the daemon's; a run says
    // what is scheduled and runs none of it.

    if serve.is_none() {
        let commands = project_commands::declared(&resolved.project).unwrap_or_default();

        for command in commands {
            let Some(schedule) = &command.schedule else {
                continue;
            };

            let next = schedule
                .next_after(admin::now_unix_ms())
                .map(|at| format!(", next due {}", admin::format_time(at)))
                .unwrap_or_default();
            muru_common::muru_println!(
                "command {} is scheduled ({}{next}); muructl run runs no schedules: \
                 muructl command run {} runs it now",
                command.name,
                schedule.describe(),
                command.name
            );
        }
    }

    if serve.is_some() {
        // Section 13.9: a container's production command needs no warning.
    } else if let (Some(mode), Some((_, opened, _))) = (&detour, &detour_held) {
        // Section 13.12: what the detour takes, and what the run keeps of
        // development mode behind the daemon.

        let traffic = opened
            .detour
            .as_ref()
            .map(|detour| detour.traffic.clone())
            .unwrap_or_default();
        let paths = opened
            .detour
            .as_ref()
            .map(|detour| detour.paths.clone())
            .unwrap_or_default();
        muru_common::muru_println!(
            "traffic: {}{}",
            detour::takes(&traffic, &mode.app, &paths),
            if traffic == "preview" {
                "; muructl preview gives an entry link"
            } else {
                ""
            }
        );
        muru_common::muru_println!(
            "development mode: error pages show tracebacks, no releases are kept{}, and the \
             daemon's edge serves the clients and compresses; Ctrl-C ends the detour",
            if resolved.serving.reload {
                ", the run reloads on change"
            } else {
                ""
            }
        );
    } else if development {
        muru_common::muru_println!(
            "development mode: error pages show tracebacks, no releases are kept{} and {}; \
             production runs under the daemon (muructl daemon start)",
            if resolved.serving.reload {
                ", the run reloads on change"
            } else {
                ""
            },
            if tunnel_view.is_some() {
                "only loopback and the tunnel are served"
            } else {
                "only loopback is served"
            }
        );
    } else {
        muru_common::muru_println!(
            "--public: development behaviors are off, but muructl run is not the \
             supported way to run in production; that is the daemon (muructl daemon start)"
        );
    }

    // Section 4.20: the reserved prefix answers to the run's own names
    // besides loopback, or for a detour to whatever name the daemon routes
    // to it, and with --toolbar the edge inserts the toolbar into HTML
    // pages, which the start-up says.

    if development && serve.is_none() {
        match &detour_held {
            Some((_, opened, _)) => edge
                .links()
                .set_detour(opened.detour.as_ref().map(|detour| detour.traffic.clone())),
            None => edge.links().set_hosts(resolved.serving.hosts.clone()),
        }

        if resolved.serving.toolbar {
            edge.links().set_toolbar();
            muru_common::muru_println!(
                "toolbar on: the edge inserts it into HTML pages, with each request's record \
                 under /_muru/toolbar/"
            );
        }
    }

    if let Some(tls) = &tls {
        match (&tls.development, &resolved.serving.tls_cert) {
            (Some(certificate), _) => {
                for line in certificate.describe().lines() {
                    muru_common::muru_println!("{}", line.trim_start_matches("muru: "));
                }
            }
            (None, Some(path)) => {
                muru_common::muru_println!("TLS certificate from {}", path.display())
            }
            (None, None) => {}
        }
    }

    // Section 13.17: the tunnel's address, who it is open to and an entry
    // link.

    if let Some(view) = &tunnel_view {
        for line in view.lines() {
            muru_common::muru_println!("{line}");
        }
    }

    let release_number = Arc::new(AtomicU32::new(1));

    // Section 13.10: what status --processes lists, and the live figures,
    // sampled every second from the edge's counters and the workers'
    // reports.

    let mut groups = vec![muru_edge::routing::DEFAULT_GROUP.to_owned()];
    groups.extend(resolved.groups.keys().cloned());
    let run_processes = run_admin::RunProcesses::new(
        if serve.is_some() { "serve" } else { "run" },
        label.clone(),
        resolved.entrypoint.clone(),
        groups,
        serving_on.clone(),
        Arc::clone(&release_number),
        system.limits(),
    );
    run_processes.host(current.pid(), current.relay_pid());

    // Sections 7.7 and 13.9: under serve in a cgroup v2, the limits are
    // read again at every memory check and the memory guard watches
    // memory.max. The start's warnings come now, the preload's once the
    // host says what it holds.

    let mut limits_watch = serve.as_ref().and_then(|mode| {
        let limits = mode.limits.clone()?;
        let spool = spool.as_ref().map(|spool| serve_limits::Spool {
            spool: Arc::clone(spool),
            rule: mode.spool.clone(),
        });

        let most = scaling
            .as_ref()
            .map(|scaling| scaling.lock().expect("scaling poisoned").most_workers());

        Some(serve_limits::Watch::new(
            limits,
            &spec,
            most.as_ref(),
            format!("{label}@r1"),
            spool,
            Arc::clone(&run_processes.limits),
        ))
    });

    if let Some(watch) = &limits_watch {
        for warning in watch.warnings() {
            muru_common::muru_println!("warning: {warning}");
        }
    }

    let mut limits_tick = tokio::time::interval(
        limits_watch
            .as_ref()
            .map_or(Duration::from_secs(3600), serve_limits::Watch::interval),
    );
    limits_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_workers: Vec<muru_controller::host::WorkerStatus> = Vec::new();
    let mut last_replacing: Vec<muru_controller::host::MemoryReplacement> = Vec::new();

    if let Some(scaling) = &scaling {
        let _ = run_processes.scaling.set(Arc::clone(scaling));
    }

    // Issue 1297: a development run reads its groups' signals as serve
    // does, for what holds each back, with every count fixed: nothing
    // it decides is acted on, and muructl scale is still the daemon's.

    let diagnosing = scaling.clone().or_else(|| {
        let (default, named) = muru_controller::config::resolve_scalings(
            resolved.scaling.as_ref(),
            &resolved.groups,
            resolved.processes as u32,
        )
        .ok()?;
        let fixed =
            |spec: muru_controller::model::ScalingSpec| muru_controller::model::ScalingSpec {
                mode: muru_config::ScalingMode::Static,
                ..spec
            };

        Some(Arc::new(std::sync::Mutex::new(
            serve_scaling::Scaling::new(
                &label,
                "r1",
                &spec,
                (
                    fixed(default),
                    named
                        .into_iter()
                        .map(|(group, spec)| (group, fixed(spec)))
                        .collect(),
                ),
                resolved.interface,
                None,
            ),
        )))
    });

    if let Some(diagnosing) = &diagnosing {
        let _ = run_processes.diagnosing.set(Arc::clone(diagnosing));
    }

    let history = Arc::new(muru_dashboard::History::new());

    {
        let processes = Arc::clone(&run_processes);
        let pools = edge.pools();
        let access_log = edge.access_log();
        let connections = edge.connections();
        let scaling = scaling.clone();
        let diagnosing = diagnosing.clone();
        let host_link = Arc::clone(&host_link);
        let run_events = Arc::clone(&run_events);
        let subject = format!("{label}@r1");
        let history = Arc::clone(&history);

        tokio::spawn(async move {
            let mut sampler = muru_dashboard::Sampler::default();
            let mut ticks = tokio::time::interval(std::time::Duration::from_secs(1));

            loop {
                ticks.tick().await;
                let routing = pools.current();
                let samples = muru_edge::metrics::edge_samples(&access_log, &routing, &connections);
                processes.observe(&samples);

                // Section 10.7: a point of history a second, from the
                // same samples with the workers' CPU counted in the
                // utilization, whether or not a dashboard draws it
                // (issue 560).

                let mut counted = samples.clone();
                processes.count_cores(&mut counted);
                let workers = routing.default_pool().workers().len() as u64;
                let reading = muru_controller::dashboard::reading(&counted, workers);
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::SystemTime::UNIX_EPOCH)
                    .map_or(0, |since| since.as_secs());

                if let Some(point) = sampler.observe(now, reading) {
                    history.record(point);
                }

                // Section 13.9: the groups' policies, from the same
                // samples, with no scale-out while the guard acts.

                let ready = routing
                    .default_pools()
                    .into_iter()
                    .map(|(group, pool)| (group, pool.workers().len() as u32))
                    .collect();

                let Some(scaling) = &scaling else {
                    // A development run: the signals are read for the
                    // diagnoses alone.

                    if let Some(diagnosing) = &diagnosing {
                        let mut diagnosing = diagnosing.lock().expect("scaling poisoned");
                        diagnosing.released(&processes.release());
                        let _ = diagnosing.step(&samples, &ready, &processes.statuses(), false);
                    }

                    continue;
                };
                let acting = processes
                    .limits
                    .lock()
                    .expect("limits report poisoned")
                    .as_ref()
                    .is_some_and(|limits| matches!(limits.guard.as_str(), "replacing" | "holding"));
                let (requests, events) = scaling.lock().expect("scaling poisoned").step(
                    &samples,
                    &ready,
                    &processes.statuses(),
                    acting,
                );

                for (kind, level, message) in events {
                    muru_common::muru_println!("{message}");
                    run_events.record(kind, &subject, level, &message);
                }

                for (group, count) in requests {
                    host_link
                        .lock()
                        .expect("host link poisoned")
                        .scale(&group, count);
                }
            }
        });
    }

    let mut dashboard_address = None;

    if let Some(listener) = dashboard_listener {
        match dashboard::start(
            listener,
            dashboard::Inputs {
                development,
                app: resolved.entrypoint.clone(),
                label: label.clone(),
                host: Arc::clone(&host_link),
                listen: edge.local_addr(),
                https: edge.https_addr(),
                started: std::time::Instant::now(),
                started_at: std::time::SystemTime::now(),
                project: resolved
                    .project
                    .canonicalize()
                    .unwrap_or_else(|_| resolved.project.clone()),
                release: Arc::clone(&release_number),
                pools: edge.pools(),
                connections: edge.connections(),
                access_log: edge.access_log(),
                system: Arc::clone(&system),
                logs: logs.clone(),
                processes: Arc::clone(&run_processes),
                recorder: recorder.clone(),
                tunnel: tunnel_view.clone(),
                history: Arc::clone(&history),
            },
        )
        .await
        {
            Ok(address) => {
                muru_common::muru_println!("dashboard on http://{address}/");

                // Section 4.20: each response of a development run names
                // its request's page, under the address the dashboard is
                // reached at, as the login links do.

                if development {
                    let reached = std::env::var("MURU_DASHBOARD_URL")
                        .ok()
                        .filter(|url| !url.trim().is_empty())
                        .unwrap_or_else(|| format!("http://{address}/"));
                    edge.links().set_dashboard(reached.trim());
                }

                dashboard_address = Some(address);
            }
            Err(error) => {
                stop_tunnel(tunnel.take(), tunnel_grace).await;
                current.stop(stop_budget).await;
                let _ = std::fs::remove_dir_all(&run_dir);
                return Err(error.context("the dashboard cannot be served"));
            }
        }
    }

    // Section 13.1: the admin socket, in the run's own directory; muructl
    // finds it through the run's registry entry.

    let (admin_stop_tx, admin_stop_rx) = tokio::sync::oneshot::channel::<()>();
    let commands = muru_controller::commands::Underway::default();
    let mut admin_serving = None;

    if let Some(registration) = &registration {
        registration.served(&serving_on, dashboard_address);

        if let Some(directory) = &library.pythonpath {
            registration.note_runtime(directory);
        }
    }

    // The address to open: the application's own name on a loopback
    // listener, which keeps this project's cookies from the next one's.

    if serve.is_none()
        && detour_held.is_none()
        && let Some(choice) = registration
            .as_ref()
            .and_then(run_admin::Registration::record)
            .and_then(|record| open::start_choice(&record))
    {
        muru_common::muru_println!("{label} is at {}", choice.url);
    }

    // Section 13.8: commands run from the project directory, or from
    // where this run was started, reach it.

    let reached = serve.is_none().then(|| {
        let here = std::env::current_dir()
            .and_then(|directory| directory.canonicalize())
            .ok();

        match here {
            Some(here) if here != project => format!("{} or {}", project.display(), here.display()),
            _ => project.display().to_string(),
        }
    });

    // Issue 764: once the addresses are known, the title names them too,
    // so `pgrep -f` finds a run by its port, and a development run says
    // its process id, written beside its admin socket, for a script that
    // started it in the background to stop exactly that run.

    let mut title = match &detour_held {
        Some((_, opened, _)) => format!("{title} {}", detour::name(opened)),
        None => match &serve_socket {
            Some(socket) => format!("{title} {socket}"),
            None => format!("{title} {}", edge.local_addr()),
        },
    };

    if let Some(address) = dashboard_address {
        title.push_str(&format!(" dashboard {address}"));
    }

    muru_common::title::set(&title, short);

    if serve.is_none() {
        let pid = std::process::id();

        match registration
            .as_ref()
            .and_then(|registration| registration.write_pid(pid))
        {
            Some(path) => muru_common::muru_println!("pid {pid}, written to {}", path.display()),
            None => muru_common::muru_println!("pid {pid}"),
        }
    }

    if let Some(registration) = &registration {
        let mut listeners = match &detour_held {
            Some((_, opened, _)) => vec![format!("detour {}", detour::name(opened))],
            None => match &serve_socket {
                Some(socket) => vec![socket.to_string()],
                None => vec![format!("http://{}", edge.local_addr())],
            },
        };

        if let Some(https) = edge.https_addr() {
            listeners.push(format!("https://{https}"));
        }

        let state = Arc::new(RunState {
            app: label.clone(),
            release: Arc::clone(&release_number),
            detour_release: detour_release.clone(),
            project: project.clone(),
            run_dir: run_dir.clone(),
            socket: registration.socket.clone(),
            instance_id: registration.id.to_string(),
            listeners,
            dashboard: dashboard_address,
            started_unix_ms: std::time::SystemTime::now()
                .duration_since(std::time::SystemTime::UNIX_EPOCH)
                .map_or(0, |since| since.as_millis() as u64),
            pools: edge.pools(),
            connections: edge.connections(),
            access_log: edge.access_log(),
            filters: Arc::clone(&filters),
            logs: logs.clone(),
            host: Arc::clone(&host_link),
            served: Arc::clone(&served),
            commands: commands.clone(),
            events: Arc::clone(&run_events),
            settings: Arc::clone(&settings),
            processes: Arc::clone(&run_processes),
            recorder: recorder.clone(),
            history: Arc::clone(&history),
            imports: Arc::clone(&import_reports),
            services: Arc::clone(&services),
            places: resolved.places.clone(),
            named: resolved.listing(),
            spool: Some(spool_dir.clone()),
            caps: status_caps(&args, &resolved),
            system: Arc::clone(&system),
            tunnel: tunnel_view.clone(),
            named_tunnel: named_tunnel.clone(),
        });

        match run_admin::serve(state, admin_stop_rx).await {
            Ok(serving) => {
                muru_common::muru_println!("admin socket {}", registration.socket.display());

                if let Some(reached) = &reached {
                    muru_common::muru_println!(
                        "muructl commands run from {reached} reach this run"
                    );

                    // Issue 714: the newest run of a project is reached,
                    // so the runs of it already listening are named, with
                    // how to reach them.

                    let records = admin::running_instances();

                    for other in run_admin::runs(&runtime).iter().filter(|other| {
                        other.project == project && other.socket != registration.socket
                    }) {
                        muru_common::muru_println!(
                            "another development run of this project is listening, {} {}; {} reaches it",
                            other.app,
                            other.on(),
                            admin::reach_run(&other.socket, &records)
                        );
                    }
                }

                admin_serving = Some(tokio::spawn(serving));
            }
            Err(error) => muru_common::muru_println!("no admin socket: {error:#}"),
        }
    }

    // Section 13.12: --open-preview opens an entry link once the detour
    // is open; the edge takes it once it runs, below.

    if let (Some(mode), Some((_, opened, _))) = (&detour, &detour_held)
        && mode.open_preview
        && let Err(error) = detour::open_preview(
            &mode.daemon,
            opened,
            mode.preview_name.as_deref(),
            mode.any_name,
        )
        .await
    {
        muru_common::muru_println!("no preview link: {error:#}");
    }

    // Issue 815: the browser opens on the run's own URL once, now that it
    // answers, and not on later reloads.

    if args.open && serve.is_none() {
        let url = registration
            .as_ref()
            .and_then(run_admin::Registration::record)
            .and_then(|record| open::record_choices(&record).into_iter().next());

        if let Some(url) = url {
            std::thread::spawn(move || browser::open(&url.url));
        }
    }

    let (changed_tx, mut changed) = mpsc::channel::<PathBuf>(64);

    // Section 13.17: a tunnel that comes back under another name starts
    // a new release, as a change does, for the workers to see it.

    let (moved_tx, mut moved) = mpsc::channel::<()>(1);
    let mut requires_python =
        muru_provision::interpreter::requires_python(&resolved.project).map(|set| set.to_string());

    if let Some(watch) = reload_watch {
        let except = if resolved.serving.reload_exclude.is_empty() {
            String::new()
        } else {
            format!(", except {}", resolved.serving.reload_exclude.join(", "))
        };

        let watched = watch
            .directories()
            .iter()
            .map(|directory| directory.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");

        // Issue 723: what an enclosing repository's ignore files would
        // hide is said, and so is a watch with nothing to watch.

        let own_rules = watch.ignored_by_enclosing().to_vec();
        let empty = watch.holds_no_file();

        // The baseline is taken before the watch is announced, so any
        // change made after the line below is seen.

        let watching = watch.start(WATCH_INTERVAL, changed_tx);
        muru_common::muru_println!(
            "watching {watched} for changes to {}{except}",
            include.join(", ")
        );

        for directory in &own_rules {
            muru_common::muru_println!(
                "{} is ignored by the repository around it, so only its own ignore files apply to it",
                directory.display()
            );
        }

        if empty {
            muru_common::muru_println!(
                "no file in {watched} matches {}, so no change reloads the run",
                include.join(", ")
            );
        }

        tokio::spawn(watching);
    } else {
        drop(changed_tx);
    }

    // Section 9.17: the services start once the application's workers
    // are ready, and before the probes say so: a required service is
    // part of the container's health from the first answer.

    take_services(
        &services,
        &resolved.serving.services,
        &project,
        &served,
        &label,
        1,
        &resolved.places,
    )
    .await;

    if let Some(health) = &health {
        health.services(
            services
                .lock()
                .await
                .required()
                .into_iter()
                .map(|(name, running, _)| (name, running))
                .collect(),
        );

        let required = std::iter::once(muru_edge::routing::DEFAULT_GROUP.to_owned())
            .chain(
                resolved
                    .groups
                    .iter()
                    .filter(|(_, group)| group.optional != Some(true))
                    .map(|(name, _)| name.clone()),
            )
            .collect();
        health.started(serve_admin::Serving {
            pools: edge.pools(),
            access_log: edge.access_log(),
            connections: edge.connections(),
            required,
            settings: serde_json::json!({
                "app": label,
                "entrypoint": resolved.entrypoint,
                "listen": serve_socket
                    .as_ref()
                    .map_or_else(|| edge.local_addr().to_string(), ToString::to_string),
                "processes": resolved.processes,
                "threads": resolved.threads,
                "groups": resolved.groups.keys().collect::<Vec<_>>(),
                "mounts": resolved.mounts.keys().collect::<Vec<_>>(),
                "python": python.python.display().to_string(),
                "runtime_library": library.version,
            }),
            limits: Arc::clone(&run_processes.limits),
            processes: Arc::clone(&run_processes),
        });
    }

    // Section 13.12: the detour is held open while the run runs, and
    // opened again when its stream ends.

    let holding = match (&detour, detour_held) {
        (Some(mode), Some((stream, _, request))) => Some(detour::hold(
            stream,
            mode.daemon.clone(),
            request,
            edge.links(),
        )),
        _ => None,
    };

    let pools = edge.pools();
    let drainer = edge.drainer();

    // Issue 715: the requests in flight, for a killed worker's evidence.

    let in_flight = edge.access_log();
    let mut serving = tokio::spawn(edge.run());
    let mut release = 1;

    // Section 9.17: the services are looked at once a second.

    let mut services_tick = tokio::time::interval(Duration::from_secs(1));
    services_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    // Section 13.17: and so is the tunnel.

    let mut tunnel_tick = tokio::time::interval(Duration::from_secs(1));
    tunnel_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    // Section 13.18: and a serve's named tunnel.

    let mut serve_tunnel_tick = tokio::time::interval(Duration::from_secs(1));
    serve_tunnel_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    // Ctrl-C and SIGTERM both stop the run in order: the host is told to
    // stop and its workers finish what they are serving.

    let mut signaled = false;

    // Issue 982: the last event recorded from the host, by its number.

    let mut events_recorded = muru_controller::host::Recorded::default();

    let outcome = loop {
        tokio::select! {
            served = &mut serving => {
                break served.map_err(anyhow::Error::from).and_then(|result| result);
            }
            _ = interrupt.recv() => {
                signaled = true;
                break Ok(());
            }
            _ = terminate.recv() => {
                signaled = true;
                break Ok(());
            }
            status = current.exited() => {
                break Err(anyhow::anyhow!("the host exited with {}", status?));
            }
            Some(event) = host_messages.recv() => {
                // Issue 988: a control connection that ended is made
                // again while the host runs. A host that has exited is
                // not connected to; the branch above says so a moment
                // later.

                let message = match event {
                    muru_controller::host::ControlEvent::Message(message) => *message,
                    muru_controller::host::ControlEvent::Attached { control, .. } => {
                        muru_common::muru_println!(
                            "the control connection to the host ended and was made again"
                        );
                        host_link.lock().expect("host link poisoned").reattach(Some(control));
                        continue;
                    }
                    muru_controller::host::ControlEvent::Ended { answer, .. } => {
                        host_link.lock().expect("host link poisoned").reattach(None);
                        let _ = answer.send(matches!(current.try_exited(), Ok(None)));
                        continue;
                    }
                };

                if let Some(health) = &health {
                    health.host_heard();
                }

                // Sections 7.6 and 7.7: the host replaced a worker, so
                // the edge routes to the new socket, and the host hears
                // that it does before it stops the old one.

                match message {
                    muru_controller::host::HostMessage::Workers { version, sockets, groups, workers, interfaces, .. } => {
                        if let (Some(scaling), Some(interface)) = (
                            &diagnosing,
                            interfaces.first().and_then(|(_, interface)| interface.parse().ok()),
                        ) {
                            scaling.lock().expect("scaling poisoned").sized_for(interface);
                        }

                        run_processes.workers(workers, &interfaces);

                        let release = format!("r{}", current.release);
                        let kept = pools.current().kept(&label, &release);

                        // Section 13.9 (issue 662): a group with no worker in
                        // routing for a moment, its last stopping before its
                        // replacement starts, holds requests until one is
                        // back, up to the queue timeout, as the daemon's do.

                        let waiting: Vec<String> = std::iter::once(muru_edge::routing::DEFAULT_GROUP.to_owned())
                            .chain(groups.iter().map(|(name, _)| name.clone()))
                            .collect();
                        let connected = muru_edge::routing::AppPools::connect(
                            &label,
                            &release,
                            &sockets,
                            &group_sockets_from(&groups, &group_tables, resolved.max_queued_requests),
                            &mounts,
                            redirect_flags,
                            &kept,
                        )
                        .await
                        .map(|pools| {
                            pools
                                .with_errors(Arc::clone(&error_policy))
                                .with_grpc_web(&resolved.grpc_web_origins)
                                .with_static_dirs(static_paths.clone())
                                .with_limits(served_limits(&resolved.served))
                                .with_queue_limits(resolved.max_queued_requests, 0)
                                .with_waking(&waiting)
                        })
                        .and_then(|pools| {
                            pools
                                .with_requests(&resolved.requests)
                                .and_then(|pools| pools.with_rewrite(&resolved.rewrite))
                                .map_err(anyhow::Error::msg)
                        })
                        .map(|pools| pools.with_classes(Arc::clone(&client_classes)));

                        match connected {
                            Ok(connected) => {
                                pools.replace(connected);
                                host_link.lock().expect("host link poisoned").acknowledge(version);
                            }
                            Err(error) => {
                                muru_common::muru_println!("the workers could not be reconnected: {error:#}");
                            }
                        }
                    }
                    muru_controller::host::HostMessage::Event { kind, level, message, group, reason, data, evidence, time_unix_ms, number } => {
                        // Issue 982: the host is told the event is
                        // recorded, and one it sends again, to a
                        // connection made again before it heard so, is
                        // not recorded twice.

                        if let Some(number) = number {
                            let new = events_recorded.take(number);
                            host_link.lock().expect("host link poisoned").recorded(number.seq);

                            if !new {
                                continue;
                            }
                        }


                        // The host has logged the event, and its line is
                        // the one the terminal shows; the run counts it
                        // and keeps it for muructl events, and its
                        // evidence goes to the records of the requests it
                        // names (issue 706). One the host held while
                        // nothing was connected carries the time it
                        // happened.

                        let release = format!("r{}", current.release);
                        run_admin::count_worker_event(&label, &release, &kind, &group, &reason);
                        run_events.record_at(&kind, &format!("{label}@{release}"), &level, &message, data.map(|data| *data), time_unix_ms);

                        if let (Some(mut evidence), Some(recorder)) = (evidence, &recorder) {
                            if KILLS.contains(&kind.as_str()) {
                                add_in_flight(&mut evidence, &group, &in_flight.requests());
                            }

                            recorder.capture(&evidence);
                        }
                    }
                    muru_controller::host::HostMessage::Capture(evidence) => {
                        if let Some(recorder) = &recorder {
                            recorder.capture(&evidence);
                        }
                    }
                    muru_controller::host::HostMessage::Loaded { outcome, ms, imports, first } => {
                        // Issue 753: the host's load, a gauge and, the
                        // first time it says so, an event.

                        let release = format!("r{}", current.release);
                        run_admin::set_release_load(&label, &release, ms);

                        if first {
                            let message = muru_controller::host::loaded_message(&outcome, ms, imports.as_ref());
                            run_events.record("release.loaded", &format!("{label}@{release}"), "info", &message);
                        }
                    }
                    muru_controller::host::HostMessage::Imports { part, parts, data } => {
                        import_reports.take(&format!("r{}", current.release), part, parts, data);
                    }
                    muru_controller::host::HostMessage::Response { id, workers, error } => {
                        host_link.lock().expect("host link poisoned").answer(id, workers, error);
                    }
                    muru_controller::host::HostMessage::Restart { total, left, started_unix_ms, group } => {
                        run_admin::set_restart((left > 0).then_some(muru_proto::admin::v1::RestartStatus {
                            total,
                            left,
                            started_unix_ms,
                            group,
                        }));
                    }
                    muru_controller::host::HostMessage::Status { workers, host_rss, memory_replacements, swaps_waiting, .. } => {
                        run_admin::set_worker_statuses(&label, &format!("r{}", current.release), &workers);
                        run_admin::set_swaps_waiting(&label, &format!("r{}", current.release), swaps_waiting);

                        // The relay may have been started again since.

                        run_processes.host(current.pid(), current.relay_pid());

                        if let Some(watch) = &mut limits_watch {
                            watch.host(host_rss);
                            last_workers.clone_from(&workers);
                            last_replacing = memory_replacements;
                        }

                        if let Some(scaling) = &diagnosing {
                            scaling.lock().expect("scaling poisoned").statuses(&workers);
                        }

                        run_processes.status(workers);
                    }
                }
            }
            _ = tunnel_tick.tick(), if tunnel.is_some() => {
                let Some(running) = &mut tunnel else {
                    continue;
                };

                // Losing the tunnel never stops the run: its agent is
                // started again for as long as the run lasts, and each
                // time it comes up the run says where, with a new link.

                for event in running.check().await {
                    // A tunnel that came up is said by its lines, below.

                    match event.level {
                        _ if event.up.is_some() => {}
                        "error" => muru_common::muru_println!("error: {}", event.message),
                        "warning" => muru_common::muru_println!("warning: {}", event.message),
                        _ => muru_common::muru_println!("{}", event.message),
                    }

                    run_events.record(event.kind, &label, event.level, &event.message);

                    if event.kind == "tunnel.exited" {
                        let lines = running.last_lines();

                        for line in lines.iter().skip(lines.len().saturating_sub(5)) {
                            muru_common::muru_println!("tunnel: {line}");
                        }

                        if let Some(meaning) = muru_controller::tunnel::explain(&lines) {
                            muru_common::muru_println!("{meaning}");
                        }
                    }

                    let Some(up) = &event.up else {
                        continue;
                    };

                    let view = running.view();

                    for line in view.lines() {
                        muru_common::muru_println!("{line}");
                    }

                    if up.renamed {
                        served.set_tunnel_url(view.url());
                        let _ = moved_tx.try_send(());
                    }
                }
            }
            _ = serve_tunnel_tick.tick(), if serve_tunnel.is_some() => {
                let Some(running) = &mut serve_tunnel else {
                    continue;
                };

                // Section 13.18: the agent starts when everything else
                // of readiness passes. One that cannot be started ends
                // a container that needs its tunnel, and is tried again
                // for one that does not.

                if !running.started() {
                    let ready = health
                        .as_ref()
                        .is_some_and(|health| health.ready_but_for_tunnel());

                    if !ready {
                        continue;
                    }

                    match running.start().await {
                        Ok(()) => {
                            let message = "the tunnel's agent was started";
                            muru_common::muru_println!("{message}");
                            run_events.record("tunnel.started", &label, "info", message);
                        }
                        Err(refusal) if running.required() => {
                            break Err(anyhow::anyhow!(
                                "the required tunnel's agent could not be started: {}",
                                refusal.unwrap_or_default()
                            ));
                        }
                        Err(Some(refusal)) => {
                            let message = format!(
                                "the tunnel's agent could not be started: {refusal}; it is \
                                 tried again"
                            );
                            muru_common::muru_println!("error: {message}");
                            run_events.record("tunnel.failed", &label, "error", &message);
                        }
                        Err(None) => {}
                    }

                    continue;
                }

                for event in running.check().await {
                    match event.level {
                        "error" => muru_common::muru_println!("error: {}", event.message),
                        "warning" => muru_common::muru_println!("warning: {}", event.message),
                        _ => muru_common::muru_println!("{}", event.message),
                    }

                    run_events.record(event.kind, &label, event.level, &event.message);

                    if event.kind == "tunnel.exited" {
                        let lines = running.last_lines();

                        for line in lines.iter().skip(lines.len().saturating_sub(5)) {
                            muru_common::muru_println!("tunnel: {line}");
                        }
                    }
                }

                // A required tunnel is part of the container's health,
                // and one whose agent keeps exiting ends the container,
                // for whatever runs it to replace.

                if running.required() {
                    if let Some(health) = &health {
                        health.tunnel(running.up());
                    }

                    if running.failed() {
                        break Err(anyhow::anyhow!(
                            "the required tunnel's agent keeps exiting, and is not started again"
                        ));
                    }
                }
            }
            _ = services_tick.tick() => {
                let (reports, required) = {
                    let mut services = services.lock().await;
                    (services.check().await, services.required())
                };

                for (name, report) in reports {
                    match report.level {
                        "error" => muru_common::muru_println!(
                            "error: service {name} {}", report.message
                        ),
                        "warning" => muru_common::muru_println!(
                            "warning: service {name} {}", report.message
                        ),
                        _ => muru_common::muru_println!("service {name} {}", report.message),
                    }
                }

                // Under serve a required service is part of the
                // container's health, and one that has failed for good
                // ends the container, for whatever runs it to replace.

                if let Some(health) = &health {
                    health.services(
                        required
                            .iter()
                            .map(|(name, running, _)| (name.clone(), *running))
                            .collect(),
                    );

                    if let Some((name, _, _)) = required.iter().find(|(_, _, failed)| *failed) {
                        break Err(anyhow::anyhow!(
                            "the required service {name} has failed, and is not started again"
                        ));
                    }
                }
            }
            _ = limits_tick.tick(), if limits_watch.is_some() => {
                let Some(watch) = &mut limits_watch else {
                    continue;
                };

                let holders = services.lock().await.holders();

                match watch.check(&last_workers, &last_replacing, &holders) {
                    muru_controller::guard::Action::Replace { group, index, pid, reason, .. } => {
                        // Section 13.9: a group with a policy above its
                        // fewest workers is scaled in by the worker.

                        let name = muru_common::worker::WorkerName::new(&group, index);
                        let current = last_workers
                            .iter()
                            .filter(|worker| muru_common::worker::WorkerName::new(&worker.group, worker.index).group == name.group)
                            .count() as u32;
                        let shrunk = scaling.as_ref().and_then(|scaling| {
                            scaling
                                .lock()
                                .expect("scaling poisoned")
                                .scale_in_for_memory(&name.group, current, &reason)
                        });

                        if let Some((kind, level, message)) = &shrunk {
                            watch.scaled_in();
                            muru_common::muru_println!("{message}");
                            run_events.record(kind, &format!("{label}@r1"), level, message);
                        }

                        host_link
                            .lock()
                            .expect("host link poisoned")
                            .recycle(&name, pid, &reason, shrunk.is_some());
                    }
                    muru_controller::guard::Action::Hold(warning) => {
                        muru_common::muru_println!("warning: {warning}");
                    }
                    muru_controller::guard::Action::Stop { owner, index, pid, size, reason, .. } => {
                        // Issue 1014: a service holding the most is stopped
                        // as one over its hard limit is.

                        let over = muru_controller::instance_memory::Over::Container { size, reason };
                        let report = services
                            .lock()
                            .await
                            .service(&owner)
                            .ok()
                            .and_then(|service| service.stop_for_memory(index, pid, over));

                        if let Some(report) = report {
                            muru_common::muru_println!("warning: service {owner} {}", report.message);
                        }
                    }
                    muru_controller::guard::Action::Nothing => {}
                }
            }
            Some(cause) = reload_cause(&mut changed, &mut moved) => {
                // Section 13.17: a tunnel under another name reloads
                // with no file changed.

                let mut paths: Vec<PathBuf> = cause.into_iter().collect();

                if paths.is_empty() {
                    muru_common::muru_println!("reloading, the tunnel's address changed");
                } else {
                    settle(&mut changed, &mut paths).await;
                    muru_common::muru_println!("reloading, {} changed", describe(&paths));
                }

                // Issue 783: a change to a settings file reads the
                // project's settings again, and the release that follows
                // starts with them. What only a restart applies keeps its
                // value from the start and is named; settings that cannot
                // be used leave the current release serving.

                if is_settings_file(&paths, &settings_files(&resolved.project)) {
                    let next = match reread(&args, serve.as_ref(), &label, &release_name(release + 1), &spec, release_mounts.as_ref()).await {
                        Ok(next) => next,
                        Err(error) => {
                            muru_common::muru_println!("{error:#}; release r{} keeps serving", current.release);
                            continue;
                        }
                    };

                    if let Some(line) = restart_line(&args, &paths, &restart_settings, &restart_read, &next.resolved) {
                        muru_common::muru_println!("{line}");
                    }

                    restart_read = restart_only(&args, &next.resolved);

                    spec = next.spec;
                    static_paths = next.static_paths;
                    error_policy = next.errors;
                    group_tables = next.resolved.groups.clone();
                    mounts = mount_paths(&next.resolved);
                    redirect_flags = self::redirect_flags(&next.resolved);
                    resolved = next.resolved.keeping_restart_only(resolved);

                    // Section 4.14: the classes as the settings now give
                    // them, with what is replaced or undefined said
                    // again when it changed.

                    match muru_controller::clients::ClientPolicies::scoped(resolved.classes.classes.clone()) {
                        Ok(policies) => match client_classes.replace(&policies.classes_message) {
                            Ok(()) => *class_policies.lock().expect("classes poisoned") = policies,
                            Err(error) => muru_common::muru_println!("warning: {error}; the client classes stay as they were"),
                        },
                        Err(error) => muru_common::muru_println!("warning: {error}; the client classes stay as they were"),
                    }

                    let now = class_report(&resolved);

                    if now != class_lines {
                        for line in &now {
                            muru_common::muru_println!("{line}");
                        }
                    }

                    class_lines = now;

                    // Section 11.2: and the request filters, which take
                    // effect with the release.

                    let now = resolved.filters.report(&resolved.serving);

                    if now != filter_lines {
                        for line in &now {
                            muru_common::muru_println!("{line}");
                        }
                    }

                    filter_lines = now;

                    // Section 4.6: what a cap lowers is said again when a
                    // reload changes it.

                    let now = lowered_requests(&args, &resolved, serve.is_some());

                    for line in now.iter().filter(|line| !lowered.contains(line)) {
                        muru_common::muru_println!("warning: {line}");
                    }

                    lowered = now;

                    if serve.is_none() {
                        *settings.write().expect("settings poisoned") = print_config::run_settings(&args, &resolved);
                    }
                }

                // Section 8.2: a change to the lock, or to what names the
                // interpreter, builds before the new release starts; the
                // interpreter and the runtime library are then settled
                // again, since a pin may have changed them. A failed build
                // leaves the current release serving.

                let rebuilt = provision::rebuild(
                    &resolved.project,
                    when,
                    args.python.as_deref(),
                    resolved.python.as_deref(),
                    development,
                    &paths,
                    &mut requires_python,
                )
                .await;

                match rebuilt {
                    Ok(true) => {
                        let settled = match interpreter(&args, &resolved, true) {
                            Ok(python) => match provision::runtime(&python.probe).await {
                                Ok(library) => Some((python, library)),
                                Err(error) => {
                                    muru_common::muru_println!("{error:#}; release r{} keeps serving", current.release);
                                    None
                                }
                            },
                            Err(error) => {
                                muru_common::muru_println!("{error:#}; release r{} keeps serving", current.release);
                                None
                            }
                        };

                        let Some((python, library)) = settled else {
                            continue;
                        };

                        for note in &library.notes {
                            muru_common::muru_println!("{note}");
                        }

                        spec.python = python.python.clone();
                        spec.pythonpath = library.pythonpath.clone();
                        served.replace(spec.python.clone(), spec.pythonpath.clone());

                        if let (Some(registration), Some(directory)) =
                            (&registration, &library.pythonpath)
                        {
                            registration.note_runtime(directory);
                        }
                    }
                    Ok(false) => {}
                    Err(error) => {
                        muru_common::muru_println!("{error:#}; release r{} keeps serving", current.release);
                        continue;
                    }
                }

                loop {
                    release += 1;

                    // Issue 1055: the host's environment names this
                    // release, with the interpreter a rebuild settled.

                    match host_env(&resolved, &spec.python, &label, &release_name(release)) {
                        Ok((env, shown_env)) => {
                            spec.env = env;
                            spec.shown_env = shown_env;
                            run_tunnel::set_env(&mut spec.env, served.tunnel_url().as_deref());
                        }
                        Err(error) => {
                            muru_common::muru_println!("release r{release} failed to start: {error}; release r{} keeps serving", current.release);
                            break;
                        }
                    }

                    let watcher = relay_watcher(&label, &format!("r{release}"), &run_events);

                    let mut next = match HostProcess::start(&spec, &host_dirs(release), release, &logs, watcher) {
                        Ok(next) => next,
                        Err(error) => {
                            muru_common::muru_println!("release r{release} failed to start: {error:#}; release r{} keeps serving", current.release);
                            break;
                        }
                    };

                    tokio::select! {
                        ready = next.wait_ready(spec.ready_timeout()) => match ready {
                            Ok(()) => {
                                let connected = muru_edge::routing::AppPools::connect(
                                    &label,
                                    &format!("r{release}"),
                                    &next.default_sockets(),
                                    &group_sockets(&next, &group_tables, resolved.max_queued_requests),
                                    &mounts,
                                    redirect_flags,
                                    &muru_edge::link::Kept::default(),
                                )
                                .await
                                .map(|pools| {
                                    pools
                                        .with_errors(Arc::clone(&error_policy))
                                        .with_grpc_web(&resolved.grpc_web_origins)
                                        .with_static_dirs(static_paths.clone())
                                        .with_limits(served_limits(&resolved.served))
                                        .with_queue_limits(resolved.max_queued_requests, 0)
                                })
                                .and_then(|pools| {
                                    pools
                                        .with_requests(&resolved.requests)
                                        .and_then(|pools| pools.with_rewrite(&resolved.rewrite))
                                        .map_err(anyhow::Error::msg)
                                })
                                .map(|pools| pools.with_classes(Arc::clone(&client_classes)));

                                match connected {
                                    Ok(connected) => {
                                        filters.put(&format!("r{release}"), &resolved.filters);
                                        pools.replace(connected);
                                    }
                                    Err(error) => {
                                        muru_common::muru_println!("release r{release} failed to start: {error:#}; release r{} keeps serving", current.release);
                                        next.stop(stop_budget).await;
                                        break;
                                    }
                                }

                                // Issue 838: what the new release's workers
                                // wrote before they were ready comes first.
                                // A relay that cannot flush in time does not
                                // hold up the switch.

                                next.flush_output().await;
                                muru_common::muru_println!("switched to release r{release}");
                                release_number.store(release, Ordering::Relaxed);

                                // The services go over to the new
                                // release, so that a worker picks up the
                                // edited code as the application does.

                                take_services(
                                    &services,
                                    &resolved.serving.services,
                                    &project,
                                    &served,
                                    &label,
                                    release,
                                    &resolved.places,
                                )
                                .await;
                                let previous = std::mem::replace(&mut current, next);
                                run_processes.host(current.pid(), current.relay_pid());
                                tokio::spawn(previous.stop(stop_budget));
                                let (control, messages) = host_control(&current).await;
                                host_link.lock().expect("host link poisoned").attach(control);
                                host_messages = messages;
                                break;
                            }
                            Err(error) => {
                                muru_common::muru_println!("release r{release} failed to start: {error:#}; release r{} keeps serving", current.release);
                                next.stop(stop_budget).await;
                                break;
                            }
                        },
                        Some(path) = changed.recv() => {
                            // Section 9.8: a release still starting is abandoned
                            // when more changes arrive.

                            let mut paths = vec![path];
                            settle(&mut changed, &mut paths).await;
                            muru_common::muru_println!("{} changed again, restarting the reload", describe(&paths));
                            next.stop(stop_budget).await;
                        }
                    }
                }
            }
        }
    };

    // Section 13.12: the detour ends first, so the daemon sends its
    // traffic back to the serving release while the requests in flight
    // here finish.

    if let Some(holding) = holding {
        holding.abort();
    }

    // Section 13.18: a serve's named tunnel stops first, and readiness
    // fails at the same moment. Its agent is waited for while the edge
    // still accepts, so the requests it carries are answered and
    // Cloudflare sends this replica no more; it has the delay and the
    // drain's share of the budget, and what it takes of the delay is not
    // waited again.

    let stop_began = Instant::now();

    if let Some(running) = serve_tunnel.take() {
        if let Some(health) = &health {
            health.stopping();
        }

        let budget = serve
            .as_ref()
            .map_or(muru_controller::shutdown::DEFAULT_BUDGET, |mode| {
                mode.shutdown.budget
            });
        let kill_at = stop_began
            + budget.saturating_sub(muru_controller::shutdown::drain_reserve(
                timeouts.exit_grace,
            ));

        if running.stop(kill_at.into()).await {
            let message = format!(
                "the tunnel's agent stopped in {:.1} s, before the edge stops accepting",
                stop_began.elapsed().as_secs_f64()
            );
            muru_common::muru_println!("{message}");
            run_events.record("tunnel.stopped", &label, "info", &message);
        }
    }

    // Section 13.17: the tunnel stops first, its agent finishing the
    // requests it carries while the edge drains.

    let tunnel_stopping = tunnel
        .take()
        .map(|tunnel| tokio::spawn(stop_tunnel(Some(tunnel), tunnel_grace)));

    // Section 13.9: readiness fails first, so a platform stops sending
    // traffic while the requests in flight finish.

    if let Some(health) = &health {
        health.stopping();
    }

    if let Some(mode) = &serve
        && signaled
    {
        stopping_line(&mode.shutdown);
    }

    // Section 9.12: the commands running through the admin socket are
    // stopped as at their timeout while the rest stops, inside the same
    // budget, and waited for, so each caller hears how its command ended
    // and none is left running.

    let (verb, commands_deadline) = match &serve {
        Some(mode) => ("serve", Some(Instant::now() + mode.shutdown.budget)),
        None if muru_controller::shutdown::is_main_process() => (
            "run",
            Some(Instant::now() + muru_controller::shutdown::DEFAULT_BUDGET),
        ),
        None => ("run", None),
    };

    let mut stopping_commands = {
        let commands = commands.clone();

        tokio::spawn(async move {
            commands
                .stop_all(
                    &format!("muructl {verb} shut down"),
                    commands_deadline.map(Into::into),
                )
                .await;
        })
    };

    // Section 13.4: the edge stops accepting and lets the requests in
    // flight finish before the host is told to stop, so no request is
    // written to a worker that is going. As a container's main process
    // (section 13.3) the whole stop fits the shutdown budget, which is
    // under the grace docker stop gives, the host getting what the drain
    // leaves of it.

    if let Some(mode) = &serve {
        // Section 13.9: serve's stop runs its shutdown policy. After a
        // stop signal the listener keeps accepting for the delay, with
        // every connection closing after its response, while the
        // platform takes the pod out of its endpoints; a second signal
        // ends the delay. Then the drain and the host, inside the budget.

        let policy = &mode.shutdown;
        let deadline = stop_began + policy.budget;
        let delay = policy.delay.saturating_sub(stop_began.elapsed());

        if signaled && !delay.is_zero() {
            drainer.announce();

            tokio::select! {
                () = tokio::time::sleep(delay) => {}
                _ = interrupt.recv() => {}
                _ = terminate.recv() => {}
            }
        }

        let for_drain = deadline
            .saturating_duration_since(Instant::now())
            .saturating_sub(muru_controller::shutdown::drain_reserve(
                timeouts.exit_grace,
            ));

        if signaled {
            muru_common::log::line_of_kind(
                muru_common::log::Stream::Stdout,
                "serve.draining",
                "muru",
                format_args!(
                    "stopped accepting connections; {} still open, draining",
                    drainer.open_connections()
                ),
            );
        }

        drainer.drain(requests_budget.min(for_drain)).await;
        current
            .stop_until(
                deadline.min(Instant::now() + stop_budget + muru_controller::host::STOP_MARGIN),
                Some(muru_controller::shutdown::workers_deadline(deadline)),
            )
            .await;

        // The services stop after the application, which uses them
        // until its last request, within what is left of the budget.

        services.lock().await.stop_all(deadline).await;
    } else if muru_controller::shutdown::is_main_process() {
        let deadline = Instant::now() + muru_controller::shutdown::DEFAULT_BUDGET;
        let for_drain = deadline
            .saturating_duration_since(Instant::now())
            .saturating_sub(muru_controller::shutdown::drain_reserve(
                timeouts.exit_grace,
            ));
        drainer.drain(requests_budget.min(for_drain)).await;
        current
            .stop_until(
                deadline.min(Instant::now() + stop_budget + muru_controller::host::STOP_MARGIN),
                Some(muru_controller::shutdown::workers_deadline(deadline)),
            )
            .await;
        services.lock().await.stop_all(deadline).await;
    } else {
        drainer.drain(requests_budget).await;
        current.stop(stop_budget).await;
        services
            .lock()
            .await
            .stop_all(Instant::now() + run_services::STOP_WITHIN)
            .await;
    }

    // The lines of the last requests are written before the run exits, unless
    // the destination has stalled.

    // In development, another Ctrl-C or SIGTERM, whether during the drain
    // or while the commands are waited for, kills the commands still
    // running rather than give them their grace period. muructl serve and
    // a container's main process keep to their budget.

    if serve.is_none() && !muru_controller::shutdown::is_main_process() {
        loop {
            tokio::select! {
                _ = &mut stopping_commands => break,
                _ = interrupt.recv() => commands.kill_all(),
                _ = terminate.recv() => commands.kill_all(),
            }
        }
    } else {
        let _ = stopping_commands.await;
    }

    let _ = tokio::task::spawn_blocking(move || written.flush(Duration::from_secs(2))).await;
    let _ = admin_stop_tx.send(());

    // The admin socket finishes the streams it is sending, the commands'
    // last messages among them, unless a client holds one open, such as
    // `muructl logs --follow`.

    if let Some(serving) = admin_serving {
        let _ = tokio::time::timeout(Duration::from_secs(1), serving).await;
    }

    if let Some(stopping) = tunnel_stopping {
        let _ = stopping.await;
    }

    drop(registration);
    let _ = std::fs::remove_dir_all(&run_dir);

    if let Some(mode) = &serve {
        let _ = std::fs::remove_file(mode.run_dir.join(serve::PROBE_SOCKET));

        // The socket serve listened on is its own, so it goes with the
        // serve, as a daemon's does at a full shutdown.

        if let Some(file) = &mode.listen_socket {
            muru_controller::listen::remove(&file.path);
        }

        // And the tunnel's, with its directory.

        if let Some(planned) = &mode.tunnel {
            planned.remove();
        }
    }

    outcome
}

/// Stop a run's tunnel, when it has one: its agent is asked to stop and
/// killed when it is still there a moment after its grace period.
async fn stop_tunnel(tunnel: Option<run_tunnel::RunTunnel>, grace: Duration) {
    if let Some(tunnel) = tunnel {
        tunnel
            .stop(tokio::time::Instant::now() + grace + Duration::from_secs(1))
            .await;
    }
}

/// What starts a reload: a file that changed, or nothing but the
/// tunnel's address (section 13.17). None once nothing can.
async fn reload_cause(
    changed: &mut mpsc::Receiver<PathBuf>,
    moved: &mut mpsc::Receiver<()>,
) -> Option<Option<PathBuf>> {
    tokio::select! {
        Some(path) = changed.recv() => Some(Some(path)),
        Some(()) = moved.recv() => Some(None),
        else => None,
    }
}

/// Keep collecting changes until none has arrived for the debounce period.
async fn settle(changed: &mut mpsc::Receiver<PathBuf>, paths: &mut Vec<PathBuf>) {
    while let Ok(Some(path)) = tokio::time::timeout(DEBOUNCE, changed.recv()).await {
        paths.push(path);
    }
}

/// Name the changed files briefly: the first, and how many more.
fn describe(paths: &[PathBuf]) -> String {
    let first = paths
        .first()
        .map(|path| path.display().to_string())
        .unwrap_or_default();

    match paths.len() {
        0 | 1 => first,
        more => format!("{first} and {} more", more - 1),
    }
}

/// The events of a worker killed with its requests in flight.
const KILLS: [&str; 2] = ["worker.timeout_killed", "worker.restarted"];

/// Issue 715: a killed worker's evidence also names the requests the
/// edge has in flight on it and not yet answered, which a worker frozen
/// whole could not give up and cannot name. The worker is named as the
/// host names it, its index in its group after the group's name and a
/// slash outside the default group, as the edge counts it.
fn add_in_flight(
    evidence: &mut muru_edge::recorder::Evidence,
    group: &str,
    live: &[muru_edge::access::LiveRequest],
) {
    let within = evidence.worker.rsplit('/').next().unwrap_or_default();
    let Ok(within) = within.parse::<usize>() else {
        return;
    };

    let group = if group.is_empty() {
        muru_edge::routing::DEFAULT_GROUP
    } else {
        group
    };

    for request in live {
        if request.worker == Some(within)
            && request.group == group
            && !evidence.requests.contains(&request.request_id)
        {
            evidence.requests.push(request.request_id.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory as _;
    use clap::Parser as _;

    use super::Cli;

    // Issue 1130: the start timeout from the project's table, under
    // --timeout start=, and a group's own over the release's.

    #[test]
    fn the_start_timeout_comes_from_the_table_the_flag_and_a_group() {
        let seconds = |count: u64| std::time::Duration::from_secs(count);
        let table = toml::from_str::<muru_config::Timeouts>("start_timeout = '5m'\n").unwrap();

        let defaults = super::worker_timeouts(&[], None).unwrap();
        assert_eq!(defaults.start, seconds(120));
        assert_eq!(
            super::worker_timeouts(&[], Some(&table)).unwrap().start,
            seconds(300)
        );

        let flag = super::parse_timeout("start=10m").unwrap();
        assert_eq!(flag, ("start".to_owned(), seconds(600)));

        let release = super::worker_timeouts(&[flag], Some(&table)).unwrap();
        assert_eq!(release.start, seconds(600));

        let refused = super::worker_timeouts(&[("start".to_owned(), seconds(0))], None);
        assert!(refused.is_err());

        let own = toml::from_str::<muru_config::Timeouts>("start_timeout = '1h'\n").unwrap();
        let group = super::group_timeouts("reports", Some(&own), &release).unwrap();
        assert_eq!(group.start_timeout_ms, 3_600_000);
        let group = super::group_timeouts("plain", None, &release).unwrap();
        assert_eq!(group.start_timeout_ms, 600_000);
    }

    #[test]
    fn a_restart_only_change_is_named_once_and_not_when_changed_back() {
        let setting = |key: &str, value: &str| (key.to_owned(), value.to_owned());
        let started = [setting("access_log", "all"), setting("port", "8000")];
        let changed = [setting("access_log", "errors"), setting("port", "8000")];

        // Issue 839: the reload that changes it names it; a later reload
        // that changes nothing of the kind does not name it again.

        assert_eq!(
            super::restart_changes(&started, &started, &changed),
            ["access_log"]
        );
        assert!(super::restart_changes(&started, &changed, &changed).is_empty());

        // Changed again, it is named again; changed back to what the run
        // started with, it needs no restart.

        let again = [setting("access_log", "none"), setting("port", "8000")];
        assert_eq!(
            super::restart_changes(&started, &changed, &again),
            ["access_log"]
        );
        assert!(super::restart_changes(&started, &again, &started).is_empty());
    }

    #[test]
    fn a_killed_worker_s_evidence_takes_the_requests_in_flight_on_it() {
        let live =
            |request_id: &str, group: &str, worker: Option<usize>| muru_edge::access::LiveRequest {
                request_id: request_id.to_owned(),
                client: std::net::IpAddr::from([127, 0, 0, 1]),
                app: "shop".to_owned(),
                release: "r1".to_owned(),
                group: group.to_owned(),
                host: "127.0.0.1".to_owned(),
                virtual_host: String::new(),
                client_class: "default".to_owned(),
                method: "GET".to_owned(),
                target: "/".to_owned(),
                app_path: None,
                started: std::time::SystemTime::now(),
                age: std::time::Duration::ZERO,
                running: worker.is_some(),
                kind: "wsgi".to_owned(),
                worker,
                worker_pid: worker.map(|_| 4321),
                side: muru_edge::access::Side::Threads,
                mount: "default".to_owned(),
                route: "/".to_owned(),
                phase: "waiting for head",
                queue: None,
                dispatched: None,
                thread: None,
                status: None,
                application: None,
                bytes: 0,
                sent_by_edge: false,
                stage: "",
                steps: muru_edge::access::Steps::default(),
                cpu: None,
                said_at: None,
            };
        let requests = [
            live("A", "default", Some(1)),
            live("B", "default", Some(0)),
            live("C", "reports", Some(1)),
            live("D", "default", None),
            live("E", "default", Some(1)),
        ];

        // Issue 715: worker 1 of the default group, which gave up A.

        let mut evidence = muru_edge::recorder::Evidence {
            worker: "1".to_owned(),
            requests: vec!["A".to_owned()],
            ..muru_edge::recorder::Evidence::default()
        };
        super::add_in_flight(&mut evidence, "default", &requests);
        assert_eq!(evidence.requests, ["A", "E"]);

        let mut evidence = muru_edge::recorder::Evidence {
            worker: "reports/1".to_owned(),
            ..muru_edge::recorder::Evidence::default()
        };
        super::add_in_flight(&mut evidence, "reports", &requests);
        assert_eq!(evidence.requests, ["C"]);
    }

    #[test]
    fn only_the_commands_that_serve_or_supervise_outlive_their_reader() {
        let keeps = |line: &str| {
            let cli = Cli::try_parse_from(line.split_whitespace()).expect(line);
            super::outlives_its_reader(&cli.command)
        };

        for line in [
            "muructl run",
            "muructl serve",
            "muructl daemon run",
            "muructl exec shop -- true",
            "muructl command run migrate",
            "muructl debug attach shop --worker 0",
        ] {
            assert!(keeps(line), "{line} goes on without its reader");
        }

        for line in [
            "muructl events",
            "muructl logs shop --follow",
            "muructl status --processes --watch",
            "muructl release list",
            "muructl daemon status",
        ] {
            assert!(!keeps(line), "{line} ends when its reader goes");
        }
    }

    #[test]
    fn an_application_is_named_after_its_project_else_its_module() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let project = directory.path();

        // With no pyproject.toml, the entrypoint's top-level module.

        assert_eq!(
            super::app_name(project, "shop_site.wsgi:application"),
            "shop-site"
        );

        // The project's name wins, normalized as a package name is.

        std::fs::write(
            project.join("pyproject.toml"),
            "[project]\nname = 'Shop_Front.v2'\n",
        )
        .expect("write");
        assert_eq!(
            super::app_name(project, "shop_site.wsgi:application"),
            "shop-front-v2"
        );

        // A pyproject.toml with no usable name leaves the module.

        std::fs::write(project.join("pyproject.toml"), "[tool.muru]\nthreads = 2\n")
            .expect("write");
        assert_eq!(super::app_name(project, "app:application"), "app");
        std::fs::write(project.join("pyproject.toml"), "[project]\nname = '-x-'\n").expect("write");
        assert_eq!(super::app_name(project, "app:application"), "app");

        // Issue 1121: the app key names it over both, in pyproject.toml
        // and in a muru.toml, which is read in its place.

        std::fs::write(
            project.join("pyproject.toml"),
            "[project]\nname = 'site'\n\n[tool.muru]\napp = 'welcome'\n",
        )
        .expect("write");
        assert_eq!(super::app_name(project, "app:application"), "welcome");
        assert_eq!(super::project_name(project).as_deref(), Some("welcome"));

        std::fs::write(project.join("muru.toml"), "app = 'hello'\n").expect("write");
        assert_eq!(super::app_name(project, "app:application"), "hello");
    }

    /// Whether a line names a part of the design documents: a section, a
    /// phase or an ADR, followed by its number.
    fn names_design(line: &str) -> bool {
        let lower = line.to_lowercase();

        ["section ", "sections ", "phase ", "adr "]
            .iter()
            .any(|word| {
                lower.match_indices(word).any(|(at, _)| {
                    let starts_word = lower[..at]
                        .chars()
                        .next_back()
                        .is_none_or(|before| !before.is_alphanumeric());
                    let numbered = lower[at + word.len()..]
                        .chars()
                        .next()
                        .is_some_and(|after| after.is_ascii_digit());
                    starts_word && numbered
                })
            })
    }

    /// Help is for users, so it names no part of the design documents.
    #[test]
    fn help_names_no_design_documents() {
        // Built here, so the strings themselves do not trip the
        // repository's check of message text.

        assert!(names_design(&format!("Deploy anyway ({} 9.6)", "section")));
        assert!(names_design(&format!("arrives in {} 2", "Phase")));
        assert!(!names_design(
            "the subsection of the page, and phase out 9 times"
        ));

        let mut found = Vec::new();
        let mut pending = vec![(String::from("muructl"), Cli::command())];

        while let Some((path, mut command)) = pending.pop() {
            let help = command.render_long_help().to_string();

            for line in help.lines().filter(|line| names_design(line)) {
                found.push(format!("{path}: {}", line.trim()));
            }

            for sub in command.get_subcommands() {
                pending.push((format!("{path} {}", sub.get_name()), sub.clone()));
            }
        }

        assert!(found.is_empty(), "{}", found.join("\n"));
    }

    #[test]
    fn json_is_asked_for_only_before_the_end_of_options() {
        let line = |words: &[&str]| {
            words
                .iter()
                .map(std::ffi::OsString::from)
                .collect::<Vec<_>>()
        };

        assert!(super::asks_for_json(
            line(&["muructl", "status", "--json"]).into_iter()
        ));
        assert!(!super::asks_for_json(
            line(&["muructl", "status"]).into_iter()
        ));
        assert!(!super::asks_for_json(
            line(&["muructl", "debug", "exec", "app", "--", "--json"]).into_iter()
        ));
    }

    /// Every command that takes --json, as `muructl app list`.
    fn commands_with_json(command: &clap::Command, path: &str, found: &mut Vec<String>) {
        if command
            .get_arguments()
            .any(|argument| argument.get_id() == "json")
        {
            found.push(path.to_owned());
        }

        for sub in command.get_subcommands() {
            commands_with_json(sub, &format!("{path} {}", sub.get_name()), found);
        }
    }

    #[test]
    fn the_json_reference_lists_every_command_with_json() {
        let mut found = Vec::new();
        commands_with_json(&Cli::command(), "muructl", &mut found);
        found.sort();

        // The table's first column names each command in backticks.

        let page = include_str!("../../../docs/reference/json-output.md");
        let mut listed: Vec<String> = page
            .lines()
            .filter_map(|line| line.strip_prefix("| `muructl "))
            .filter_map(|rest| rest.split_once('`'))
            .map(|(command, _)| format!("muructl {command}"))
            .collect();
        listed.sort();

        assert_eq!(
            listed, found,
            "docs/reference/json-output.md and the commands disagree"
        );
    }
}
