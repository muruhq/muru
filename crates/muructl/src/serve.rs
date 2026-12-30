//! `muructl serve` (section 13.9 of the specification, ADR 0044): one
//! application as one release in a container, configured from the image
//! and the environment, with nothing kept between starts.
//!
//! The command lays its settings in layers, the project's `[tool.muru]`
//! table, its serve table, the file `--config` names (ADR 0108), one
//! environment variable per flag and the flags, and then serves through
//! the same code as `muructl run`, with the production behaviors on and
//! the container's own: one run directory, no installs, the admin port
//! and one output stream.

use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use clap::{Args, Parser};
use muru_controller::cgroup::Limits;

/// Where everything `serve` writes goes, unless told otherwise.
pub const DEFAULT_RUN_DIR: &str = "/run/muru";
/// Where `muructl build --runtime-dir` puts the runtime library in an
/// image, unless told otherwise.
pub const DEFAULT_RUNTIME_DIR: &str = "/opt/muru";
/// The application's address by default.
const DEFAULT_LISTEN: &str = "0.0.0.0:8080";
/// The admin port's address by default.
const DEFAULT_ADMIN_LISTEN: &str = "0.0.0.0:9090";
/// The spool's quota by default: 1 GiB.
pub const DEFAULT_SPOOL_QUOTA: u64 = 1024 * 1024 * 1024;
/// The prefix of the environment variable for each flag.
const ENV_PREFIX: &str = "MURU_SERVE_";
/// The probes' socket in the run directory.
pub const PROBE_SOCKET: &str = "probe.sock";
/// The admin socket in the run directory.
pub const ADMIN_SOCKET: &str = "admin.sock";

/// The arguments of `muructl serve`. Every setting can also come from the
/// project's serve table, the file `--config` names or an environment
/// variable named `MURU_SERVE_` and the flag in upper snake case; the
/// interpreter and the run and runtime directories have the variable and
/// no key in a table (issues 1158 and 1169).
#[derive(Debug, Args)]
pub struct ServeArgs {
    /// The application as module:callable, or the project directory whose
    /// [tool.muru] table names it (default: the working directory).
    #[arg(value_name = "ENTRYPOINT or PATH")]
    app: Option<String>,

    /// The directory to find the project in; a relative path is taken
    /// from the directory the command runs in.
    #[arg(long, value_name = "DIR")]
    chdir: Option<PathBuf>,

    /// A file of this deployment's settings, such as one it mounts, read
    /// over the project's own and over muru.serve.toml in the project
    /// directory, the image's settings in the same format: a [serve] table, [places], [vars],
    /// [[static]], [[instrumentation]], tracing, lazy_imports and
    /// import_report (also MURU_SERVE_CONFIG). A key it leaves out is the
    /// project's. A relative path is taken from the directory the command
    /// runs in, and a relative path in the file from the project.
    #[arg(long, value_name = "FILE")]
    config: Option<PathBuf>,

    #[command(flatten)]
    pub label: crate::instances::LabelArgs,

    /// Where the application is served, as IP:PORT, or as unix:/PATH for
    /// a Unix socket a proxy in the same pod connects to, in a volume
    /// both containers mount (default 0.0.0.0:8080).
    #[arg(long, value_name = "ADDRESS")]
    listen: Option<String>,

    /// The mode of the Unix socket --listen names, in octal (default
    /// 0660).
    #[arg(long, value_name = "MODE")]
    listen_mode: Option<String>,

    /// The group of the Unix socket --listen names, as a name or a
    /// number (default: the group of the socket's directory).
    #[arg(long, value_name = "GROUP")]
    listen_group: Option<String>,

    /// Where the probes and metrics are served, or off (default
    /// 0.0.0.0:9090).
    #[arg(long, value_name = "ADDRESS")]
    admin_listen: Option<String>,

    /// Serve /status on the admin port too: the release, its workers and
    /// the settings worked out, as JSON.
    #[arg(long)]
    admin_status: bool,

    /// Workers ready in every group for /readyz to pass (default 1).
    #[arg(long, value_name = "N")]
    min_ready: Option<String>,

    /// The application's name, in metrics, logs and the commands
    /// (default: app in the project's [tool.muru] table, else
    /// `[project] name` from pyproject.toml, else the entrypoint's
    /// top-level module).
    #[arg(long, value_name = "NAME")]
    name: Option<String>,

    /// The interface the entrypoint speaks: auto, wsgi, asgi or grpc.
    #[arg(long, value_name = "NAME")]
    interface: Option<String>,

    /// The entrypoint is a factory, called in each worker.
    #[arg(long)]
    factory: bool,

    /// Worker processes in the default group (default 1).
    #[arg(long, value_name = "N")]
    processes: Option<String>,

    /// Application threads per worker (default 4).
    #[arg(long, value_name = "N")]
    threads: Option<String>,

    /// Threads for synchronous code called from an ASGI application
    /// (default 8).
    #[arg(long, value_name = "N")]
    sync_threads: Option<String>,

    /// The event loop ASGI and gRPC applications run on: asyncio,
    /// Python's own and the default, or uvloop, which the project's
    /// environment must have installed. It does nothing for WSGI.
    #[arg(long = "loop", value_name = "LOOP")]
    event_loop: Option<String>,

    /// Requests an ASGI worker's event loop takes at once (default 1000).
    #[arg(long, value_name = "N")]
    concurrency: Option<String>,

    /// How long a thread computing in Python keeps the GIL once another
    /// waits for it, for example 2ms (default Python's own, 5ms). A
    /// value the application's own code sets holds over it.
    #[arg(long, value_name = "DURATION")]
    switch_interval: Option<String>,

    /// Import the application before forking: auto, true or false.
    #[arg(long, value_name = "MODE")]
    preload: Option<String>,

    /// Module providing the lifecycle hooks.
    #[arg(long, value_name = "MODULE")]
    hooks: Option<String>,

    /// Set a timeout as NAME=DURATION, as muructl run takes it, over
    /// the timeout of that name a variable or a file sets: queue,
    /// deadline, body_idle and response_idle are caps on what the
    /// application may ask for a request, and the others are values.
    /// Repeatable.
    #[arg(long = "timeout", value_name = "NAME=DURATION")]
    timeout: Vec<String>,

    /// The largest request body the application may ask for (default
    /// 100MB): a cap on the max_body_size of its settings and its
    /// requests rules. A request has 10MB where it asks for nothing.
    #[arg(long, value_name = "SIZE")]
    max_body_size: Option<String>,

    /// The largest WebSocket message the application may ask for a
    /// client to send (default 64MB): a cap on the
    /// websocket_max_message_size of its settings and its requests
    /// rules. A socket takes 1MB where it asks for nothing.
    #[arg(long, value_name = "SIZE")]
    websocket_max_message_size: Option<String>,

    /// Replace a worker after this many requests, with jitter.
    #[arg(long, value_name = "N")]
    max_requests: Option<String>,

    /// Replace a worker after this long, with jitter.
    #[arg(long, value_name = "DURATION")]
    max_lifetime: Option<String>,

    /// Workers a group may run over its count while workers are swapped
    /// (default 1); with 0 the old worker stops first.
    #[arg(long, value_name = "N")]
    max_surge: Option<String>,

    /// Workers a group may run under its count while workers are
    /// swapped (default 0).
    #[arg(long, value_name = "N")]
    max_unavailable: Option<String>,

    /// A memory setting as KEY=VALUE, as muructl run takes it, over the
    /// setting of that key a variable or a file sets. Repeatable.
    #[arg(long = "memory", value_name = "KEY=VALUE")]
    memory: Vec<String>,

    /// Open connections the listener holds at once.
    #[arg(long, value_name = "N")]
    max_connections: Option<String>,

    /// Open connections one client address may hold.
    #[arg(long, value_name = "N")]
    max_connections_per_client: Option<String>,

    /// Requests that may wait for a worker at once, 0 for no limit; one
    /// more gets a 503 at once.
    #[arg(long, value_name = "N")]
    max_queued_requests: Option<String>,

    /// Requests served on one connection before it is closed.
    #[arg(long, value_name = "N")]
    max_requests_per_connection: Option<String>,

    /// A directory of the application's own files the edge serves under
    /// a path prefix, as PREFIX=DIR, with DIR source:SUBDIR or relative
    /// for a directory in the project, static:, media: or an absolute
    /// path, in place of the entry with that prefix a variable or a file
    /// has. Repeatable.
    #[arg(long = "static", value_name = "PREFIX=DIR")]
    static_dirs: Vec<String>,

    /// Do not compress responses.
    #[arg(long)]
    no_compression: bool,

    /// Do not measure the CPU time of each request on an application
    /// thread, for the metrics, the access log and the records of
    /// requests.
    #[arg(long)]
    no_request_cpu: bool,

    /// Which requests the access log writes, as a list of request
    /// filters separated by commas: errors, http-errors,
    /// http-errors:STATUS (4xx, 5xx or one such as 404),
    /// websocket-errors, slow (a second or more), slow:DURATION or
    /// path:PATTERN, or all (the default) or none alone.
    #[arg(long, value_name = "FILTERS", value_delimiter = ',')]
    access_log: Option<Vec<String>>,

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

    /// The lines on standard output: text (the default), or json for a
    /// log collector.
    #[arg(long, value_name = "FORMAT")]
    log_format: Option<String>,

    /// Put the full UTC time in front of every line.
    #[arg(long)]
    timestamps: bool,

    /// The interpreter; a relative path with a directory in it is the
    /// project's (default: VIRTUAL_ENV, the project's .venv, /app/.venv,
    /// python3 on PATH). Not a key of the serve table.
    #[arg(long, value_name = "PATH")]
    python: Option<String>,

    /// Where everything written at run time goes; a relative path is
    /// taken from the directory the command runs in (default /run/muru,
    /// or MURU_RUN_DIR). Not a key of the serve table.
    #[arg(long, value_name = "DIR")]
    run_dir: Option<String>,

    /// Where the image holds the runtime library; a relative path is
    /// taken from the directory the command runs in (default: the build
    /// record's, else /opt/muru). Not a key of the serve table.
    #[arg(long, value_name = "DIR")]
    runtime_dir: Option<String>,

    /// The application's data directory, given to it as MURU_DATA_DIR:
    /// normally a mounted volume, which must exist and be writable; its
    /// media and uploads parts are made in it. A relative path is the
    /// project's (default: none).
    #[arg(long, value_name = "DIR")]
    data_dir: Option<String>,

    /// The media part, MURU_MEDIA_DIR, the one part ever served, a
    /// relative one taken from the data directory (default: media).
    #[arg(long, value_name = "DIR")]
    media_dir: Option<String>,

    /// The uploads part, MURU_UPLOADS_DIR, never served, a relative one
    /// taken from the data directory (default: uploads).
    #[arg(long, value_name = "DIR")]
    uploads_dir: Option<String>,

    /// The directory of built static files, MURU_STATIC_DIR, which a
    /// static entry names as static:, a relative one taken from the
    /// project (default: staticfiles).
    #[arg(long, value_name = "DIR")]
    static_dir: Option<String>,

    /// Where one of the project's named places is in the container, as
    /// NAME=DIR, over a MURU_SERVE_PLACE_NAME variable, the places of
    /// the file --config names and the serve table's. DIR is an absolute path, or a relative one, which
    /// is a directory in the project with no .. in it, and NAME:SUBDIR
    /// names a directory in another place. Repeatable.
    #[arg(long = "place", value_name = "NAME=DIR", value_parser = crate::parse_place_setting)]
    places: Vec<(String, String)>,

    /// The value of one of the project's named values in the container,
    /// as NAME=VALUE, over a MURU_SERVE_VAR_NAME variable, the vars of
    /// the file --config names and the serve table's. Repeatable.
    #[arg(long = "var", value_name = "NAME=VALUE", value_parser = crate::parse_var_setting)]
    vars: Vec<(String, String)>,

    /// The most request bodies spooled to disk at once (default 1GB, or the memory headroom when the run directory is in memory under a memory limit).
    #[arg(long, value_name = "SIZE")]
    spool_quota: Option<String>,

    /// A proxy whose forwarding headers are applied: an address, a CIDR
    /// range, or loopback, private or unix (default loopback).
    /// Repeatable.
    #[arg(long = "trusted-proxy", value_name = "ADDRESS")]
    trusted_proxy: Vec<String>,

    /// Which of the project's services run beside the application: all
    /// (the default, those that start automatically), none, or their
    /// names, separated by commas.
    #[arg(long = "services", value_name = "NAMES", value_delimiter = ',')]
    services: Vec<String>,

    /// How long the listener keeps accepting after SIGTERM, with
    /// readiness failing and every connection closing after its response
    /// (default 0s; 5s behind a Kubernetes Service).
    #[arg(long, value_name = "DURATION")]
    shutdown_delay: Option<String>,

    /// How long the whole stop may take, the delay included; what has
    /// not finished is killed (default 8s).
    #[arg(long, value_name = "DURATION")]
    shutdown_budget: Option<String>,

    /// What is served, as KEY=VALUE: commit=COMMIT gives the commit the
    /// image was built from, which ${app:revision} stands for in the
    /// project's templates, over the MURU_SERVE_METADATA_COMMIT
    /// variable. commit is the one key.
    #[arg(long = "metadata", value_name = "KEY=VALUE", value_parser = crate::release_metadata::parse_flag)]
    metadata: Vec<(String, String)>,

    /// Where the value of a secret the project names comes from, as
    /// NAME=env:VARIABLE or NAME=file:PATH, over a
    /// MURU_SERVE_SECRET_NAME variable, the secrets of the file --config
    /// names and those of muru.serve.toml. Repeatable.
    #[arg(long = "secret", value_name = "NAME=BINDING")]
    secrets: Vec<String>,

    /// Start the application's host, workers, commands and services from
    /// a clean environment: PATH, HOME, USER, LOGNAME, LANG, LC_*, TZ and
    /// TMPDIR, what pass_env names, the project's [tool.muru.env] and
    /// what Muru sets, in place of everything the container has.
    #[arg(long)]
    clean_env: bool,

    /// A variable a clean environment lets through, by name, or a name
    /// with a * suffix such as 'AWS_*', in place of MURU_SERVE_PASS_ENV
    /// and the pass_env of the serve table and the file --config names.
    /// Repeatable.
    #[arg(long = "pass-env", value_name = "NAME")]
    pass_env: Vec<String>,

    /// Print the settings that would be used, each with where it came
    /// from, and exit.
    #[arg(long)]
    print_config: bool,
}

/// The address the run's own edge is told to bind when the application
/// is served on a Unix socket instead: nothing binds it, since the edge
/// is then given the socket.
const UNUSED_BIND: SocketAddr = muru_edge::UNIX_ADDRESS;

/// Where the application is served (section 13.9): a TCP address, or a
/// Unix socket with the group and mode its file is given. The socket's
/// path is absolute, in a volume the operator mounts in both containers:
/// a sidecar reaches only what it mounts, and a bare name would be a
/// socket in the run directory, among serve's own sockets and files.
/// Serve runs as an arbitrary user and has no service user, so there is
/// no owner to name, and the group is the directory's unless one is
/// given, which with a volume's `fsGroup` both containers share.
fn listener(
    layered: &Layered,
) -> anyhow::Result<(SocketAddr, Option<muru_controller::listen::SocketFile>)> {
    use muru_config::listen::Written;

    let written = layered.text("listen").unwrap_or(DEFAULT_LISTEN);
    let (mode, group) = (layered.text("listen_mode"), layered.text("listen_group"));

    let path = match Written::parse(written) {
        Ok(Written::Tcp(address)) => {
            if let Some((key, _)) = [("mode", mode), ("group", group)]
                .iter()
                .find(|(_, value)| value.is_some())
            {
                anyhow::bail!(
                    "--listen-{key} is for a Unix socket, --listen unix:/PATH, and --listen \
                     {written} is a TCP address"
                );
            }

            return Ok((address, None));
        }
        Ok(Written::Path(path)) => path,
        Ok(Written::Name(name)) => anyhow::bail!(
            "--listen unix:{name} names no directory: give the socket's absolute path, in a \
             volume the proxy's container mounts too, such as unix:/shared/{name}"
        ),
        Err(error) => anyhow::bail!("--listen {written} {error}"),
    };

    muru_config::listen::check_path_length(&path)
        .map_err(|error| anyhow::anyhow!("--listen {written}: {error}"))?;

    let mode = match mode {
        Some(mode) => muru_config::listen::parse_mode(mode)
            .map_err(|error| anyhow::anyhow!("--listen-mode {error}"))?,
        None => muru_config::listen::DEFAULT_MODE,
    };

    let file = muru_controller::listen::SocketFile {
        path,
        owner: None,
        group: group.map(str::to_owned),
        mode,
        group_of_directory: true,
    };

    Ok((UNUSED_BIND, Some(file)))
}

/// How a setting is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// One value.
    Text,
    /// A list, comma-separated in an environment variable.
    List,
    /// On or off.
    Flag,
}

/// Every setting, by its key: the flag in snake case. Those of
/// `NOT_TABLE_KEYS` are flags and variables only.
const KEYS: &[(&str, Kind)] = &[
    ("entrypoint", Kind::Text),
    ("listen", Kind::Text),
    ("listen_mode", Kind::Text),
    ("listen_group", Kind::Text),
    ("admin_listen", Kind::Text),
    ("admin_status", Kind::Flag),
    ("min_ready", Kind::Text),
    ("interface", Kind::Text),
    ("factory", Kind::Flag),
    ("processes", Kind::Text),
    ("threads", Kind::Text),
    ("sync_threads", Kind::Text),
    ("loop", Kind::Text),
    ("concurrency", Kind::Text),
    ("switch_interval", Kind::Text),
    ("preload", Kind::Text),
    ("hooks", Kind::Text),
    ("name", Kind::Text),
    ("timeout", Kind::List),
    ("max_body_size", Kind::Text),
    ("websocket_max_message_size", Kind::Text),
    ("max_requests", Kind::Text),
    ("max_lifetime", Kind::Text),
    ("max_surge", Kind::Text),
    ("max_unavailable", Kind::Text),
    ("memory", Kind::List),
    ("max_connections", Kind::Text),
    ("max_connections_per_client", Kind::Text),
    ("max_queued_requests", Kind::Text),
    ("max_requests_per_connection", Kind::Text),
    ("static", Kind::List),
    ("no_compression", Kind::Flag),
    ("no_request_cpu", Kind::Flag),
    ("access_log", Kind::List),
    ("access_log_exclude", Kind::List),
    ("access_log_query", Kind::Text),
    ("log_format", Kind::Text),
    ("timestamps", Kind::Flag),
    ("python", Kind::Text),
    ("run_dir", Kind::Text),
    ("runtime_dir", Kind::Text),
    ("data_dir", Kind::Text),
    ("media_dir", Kind::Text),
    ("uploads_dir", Kind::Text),
    ("static_dir", Kind::Text),
    ("spool_quota", Kind::Text),
    ("trusted_proxy", Kind::List),
    ("services", Kind::List),
    ("shutdown_delay", Kind::Text),
    ("shutdown_budget", Kind::Text),
    ("clean_env", Kind::Flag),
    ("pass_env", Kind::List),
];

/// A setting's value.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Value {
    Text(String),
    List(Vec<String>),
    Flag(bool),
}

impl std::fmt::Display for Value {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Text(text) => write!(formatter, "{text:?}"),
            Self::List(items) => write!(formatter, "{items:?}"),
            Self::Flag(on) => write!(formatter, "{on}"),
        }
    }
}

/// The settings laid in layers, each with where it came from.
#[derive(Debug, Default)]
struct Layered {
    values: BTreeMap<&'static str, (Value, String)>,
    /// Where each item of a list merged by name came from (issue
    /// 1262), by the list's key and the item's name: the layer that
    /// last gave the item, kept while later layers give others.
    items: BTreeMap<(&'static str, String), String>,
    /// The static entries the layers give, over the project's own
    /// `[[tool.muru.static]]`, by path prefix.
    statics: crate::statics::Laid,
    /// Which entries of the access log's lists are the project's.
    project_lists: crate::ProjectLists,
}

/// The list settings a layer merges with the layer beneath by name
/// (ADR 0108): each item is NAME=VALUE, and an item takes the place of
/// the one with its name alone.
const BY_NAME_KEYS: &[&str] = &["timeout", "memory"];

/// The list settings a file adds to the list of the file beneath, where
/// a variable or an option gives the whole list.
const ADDED_KEYS: &[&str] = &["pass_env", "access_log_exclude"];

/// The name of a `NAME=VALUE` item of a list merged by name.
fn item_name(item: &str) -> String {
    item.split_once('=')
        .map_or(item, |(name, _)| name)
        .trim()
        .to_owned()
}

/// `under` with the items of `over` laid on it by name: an item of
/// `over` takes the place of the item with its name, or is added.
fn by_name(under: Vec<String>, over: Vec<String>) -> Vec<String> {
    let name = item_name;

    let mut merged: Vec<String> = under
        .into_iter()
        .filter(|item| !over.iter().any(|other| name(other) == name(item)))
        .collect();

    merged.extend(over);
    merged
}

impl Layered {
    fn text(&self, key: &str) -> Option<&str> {
        match self.values.get(key) {
            Some((Value::Text(text), _)) => Some(text),
            _ => None,
        }
    }

    fn list(&self, key: &str) -> &[String] {
        match self.values.get(key) {
            Some((Value::List(items), _)) => items,
            _ => &[],
        }
    }

    fn flag(&self, key: &str) -> bool {
        matches!(self.values.get(key), Some((Value::Flag(true), _)))
    }

    /// Where the item `name` of the list `key`, one merged by name,
    /// came from: the layer that gave the item in force.
    fn item_source(&self, key: &'static str, name: &str) -> Option<&str> {
        self.items.get(&(key, name.to_owned())).map(String::as_str)
    }

    /// The layer that set each cap on what the application asks for a
    /// request (section 4.6, issue 1262), in the caps' order: the two
    /// sizes from their keys, each request timeout from its item of
    /// `timeout`. None where nothing set the cap, and for an option,
    /// which the run names itself.
    fn cap_sources(&self) -> crate::CapSources {
        let named = |source: Option<&str>| {
            source
                .filter(|source| *source != crate::print_config::COMMAND_LINE)
                .map(str::to_owned)
        };

        let size = |key: &str| named(self.values.get(key).map(|(_, source)| source.as_str()));
        let timeout = |name: &str| named(self.item_source("timeout", name));

        [
            size("max_body_size"),
            timeout("queue"),
            timeout("deadline"),
            timeout("body_idle"),
            timeout("response_idle"),
            size("websocket_max_message_size"),
        ]
    }

    /// Lay `layer` over what is there (ADR 0108). A value takes the
    /// place of the one beneath, except that `timeout` and `memory` are
    /// merged by name, a file's `pass_env` and `access_log_exclude` add
    /// to those of the file beneath, and a static entry in the short
    /// form takes the place of the entry with its prefix. A list made of
    /// two layers names both, and each item of a list merged by name
    /// keeps the layer that gave it.
    fn lay(
        &mut self,
        layer: BTreeMap<&'static str, Value>,
        source: &str,
        file: bool,
    ) -> anyhow::Result<()> {
        for (key, value) in layer {
            // What takes the place of the project's list of request
            // filters, or of what it leaves out, is not the project's.

            match key {
                "access_log" => self.project_lists.include = false,
                "access_log_exclude" if !file => self.project_lists.exclude = 0,
                _ => {}
            }

            if key == "static" {
                for item in match &value {
                    Value::List(items) => items.as_slice(),
                    _ => &[],
                } {
                    let entry = crate::statics::parse_short(item)
                        .map_err(|error| anyhow::anyhow!("{source}: static {error}"))?;
                    self.statics.lay(entry, source, true);
                }

                continue;
            }

            if let (true, Value::List(over)) = (BY_NAME_KEYS.contains(&key), &value) {
                for item in over {
                    self.items.insert((key, item_name(item)), source.to_owned());
                }
            }

            let merged = match (self.values.remove(key), value) {
                (Some((Value::List(under), from)), Value::List(over))
                    if BY_NAME_KEYS.contains(&key) =>
                {
                    let given = over.len();
                    let merged = by_name(under, over);

                    let source = if merged.len() > given {
                        format!("{from}, {source}")
                    } else {
                        source.to_owned()
                    };

                    (Value::List(merged), source)
                }
                (Some((Value::List(mut under), from)), Value::List(over))
                    if file && ADDED_KEYS.contains(&key) =>
                {
                    let source = if under.is_empty() {
                        source.to_owned()
                    } else {
                        format!("{from}, {source}")
                    };

                    under.extend(over);
                    (Value::List(under), source)
                }
                (_, value) => (value, source.to_owned()),
            };

            self.values.insert(key, merged);
        }

        Ok(())
    }
}

/// The flags given, as settings.
fn from_flags(args: &ServeArgs) -> BTreeMap<&'static str, Value> {
    let mut layer = BTreeMap::new();
    let mut text = |key: &'static str, value: &Option<String>| {
        if let Some(value) = value {
            layer.insert(key, Value::Text(value.clone()));
        }
    };

    text("entrypoint", &args.app);
    text("listen", &args.listen);
    text("listen_mode", &args.listen_mode);
    text("listen_group", &args.listen_group);
    text("admin_listen", &args.admin_listen);
    text("min_ready", &args.min_ready);
    text("interface", &args.interface);
    text("processes", &args.processes);
    text("threads", &args.threads);
    text("sync_threads", &args.sync_threads);
    text("loop", &args.event_loop);
    text("concurrency", &args.concurrency);
    text("switch_interval", &args.switch_interval);
    text("preload", &args.preload);
    text("hooks", &args.hooks);
    text("name", &args.name);
    text("max_body_size", &args.max_body_size);
    text(
        "websocket_max_message_size",
        &args.websocket_max_message_size,
    );
    text("max_requests", &args.max_requests);
    text("max_lifetime", &args.max_lifetime);
    text("max_surge", &args.max_surge);
    text("max_unavailable", &args.max_unavailable);
    text("max_connections", &args.max_connections);
    text(
        "max_connections_per_client",
        &args.max_connections_per_client,
    );
    text("max_queued_requests", &args.max_queued_requests);
    text(
        "max_requests_per_connection",
        &args.max_requests_per_connection,
    );
    text("access_log_query", &args.access_log_query);
    text("log_format", &args.log_format);
    text("python", &args.python);
    text("run_dir", &args.run_dir);
    text("runtime_dir", &args.runtime_dir);
    text("data_dir", &args.data_dir);
    text("media_dir", &args.media_dir);
    text("uploads_dir", &args.uploads_dir);
    text("static_dir", &args.static_dir);
    text("spool_quota", &args.spool_quota);
    text("shutdown_delay", &args.shutdown_delay);
    text("shutdown_budget", &args.shutdown_budget);

    for (key, items) in [
        ("timeout", &args.timeout),
        ("memory", &args.memory),
        ("static", &args.static_dirs),
        ("trusted_proxy", &args.trusted_proxy),
        ("services", &args.services),
        ("pass_env", &args.pass_env),
    ] {
        if !items.is_empty() {
            layer.insert(key, Value::List(items.clone()));
        }
    }

    // The lists of request filters: one given with nothing in it is a
    // list, which leaves nothing out, or is refused where it is read.

    if let Some(given) = &args.access_log {
        layer.insert("access_log", Value::List(crate::admin::entries(given)));
    }

    if !args.access_log_exclude.is_empty() {
        let given = crate::admin::entries(&args.access_log_exclude);
        layer.insert("access_log_exclude", Value::List(given));
    }

    for (key, on) in [
        ("admin_status", args.admin_status),
        ("factory", args.factory),
        ("no_compression", args.no_compression),
        ("no_request_cpu", args.no_request_cpu),
        ("timestamps", args.timestamps),
        ("clean_env", args.clean_env),
    ] {
        if on {
            layer.insert(key, Value::Flag(true));
        }
    }

    layer
}

/// The environment's settings: `MURU_SERVE_` and the key in upper case,
/// a list separated by commas, a flag true or false.
fn from_environment(
    read: impl Fn(&str) -> Option<String>,
) -> anyhow::Result<BTreeMap<&'static str, Value>> {
    let mut layer = BTreeMap::new();

    for (key, kind) in KEYS {
        let name = format!("{ENV_PREFIX}{}", key.to_ascii_uppercase());

        let Some(raw) = read(&name) else {
            continue;
        };

        // A variable that is there and empty says nothing of which
        // requests to write.

        if *key == "access_log" && raw.trim().is_empty() {
            continue;
        }

        let value = match kind {
            Kind::Text => Value::Text(raw),
            Kind::List => Value::List(
                raw.split(',')
                    .map(str::trim)
                    .filter(|item| !item.is_empty())
                    .map(str::to_owned)
                    .collect(),
            ),
            Kind::Flag => Value::Flag(
                parse_flag(&raw).with_context(|| format!("{name}={raw:?} is not true or false"))?,
            ),
        };

        layer.insert(*key, value);
    }

    Ok(layer)
}

fn parse_flag(text: &str) -> Option<bool> {
    match text.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" | "" => Some(false),
        _ => None,
    }
}

/// A serve table, the project's or the serve file's, as settings. Its
/// static entries, places and vars are laid apart, being tables.
fn from_table(table: &muru_config::ServeSettings) -> BTreeMap<&'static str, Value> {
    let mut layer = BTreeMap::new();
    let Ok(serde_json::Value::Object(object)) = serde_json::to_value(table) else {
        return layer;
    };

    for (name, value) in object {
        // The table says compression = false where the flag says
        // --no-compression, and request_cpu likewise.

        if let Some((flag, _)) = NEGATED.iter().find(|(_, key)| *key == name) {
            layer.insert(flag, Value::Flag(value == false));
            continue;
        }

        let Some((key, kind)) = KEYS
            .iter()
            .find(|(key, _)| *key == name && *key != "static")
        else {
            continue;
        };

        let value = match value {
            serde_json::Value::String(text) if *kind == Kind::List => Value::List(vec![text]),
            serde_json::Value::String(text) => Value::Text(text),
            serde_json::Value::Number(number) => Value::Text(number.to_string()),
            serde_json::Value::Bool(on) => Value::Flag(on),
            serde_json::Value::Array(items) => Value::List(
                items
                    .into_iter()
                    .map(|item| match item {
                        serde_json::Value::String(text) => text,
                        other => other.to_string(),
                    })
                    .collect(),
            ),
            _ => continue,
        };

        layer.insert(*key, value);
    }

    layer
}

/// What makes a run `muructl serve`'s, passed to the shared serving code.
#[derive(Debug, Clone)]
pub struct Mode {
    /// Where the probes and metrics are served, or nowhere.
    pub admin_listen: Option<SocketAddr>,
    /// The Unix socket the application is served on, when `listen` names
    /// one and not a TCP address (section 13.9).
    pub listen_socket: Option<muru_controller::listen::SocketFile>,
    /// Whether `/status` is served.
    pub admin_status: bool,
    /// Workers ready in every group for `/readyz`.
    pub min_ready: usize,
    /// Where everything written at run time goes.
    pub run_dir: PathBuf,
    /// Where the image holds the runtime library.
    pub runtime_dir: PathBuf,
    /// What named the runtime directory, when something did rather than
    /// the default: a setting, or the environment's build record.
    pub runtime_dir_from: Option<String>,
    /// What named the interpreter, when it was not the flag: the
    /// variable or the image's environment.
    pub python_from: Option<String>,
    /// The static entries serve's layers give, laid over the project's
    /// own by path prefix (ADR 0108).
    pub statics: crate::statics::Laid,
    /// The client classes the serve files give (issue 1172), the
    /// highest level first: the file a flag or the variable names, then
    /// muru.serve.toml. The project's own come after them.
    pub classes: Vec<muru_controller::clients::Level>,
    /// The request filters the serve files define (section 11.2), by
    /// level. The project's own come after them.
    pub filters: ServeFilters,
    /// What the project's secrets are bound to (issue 1185): the
    /// options, the variables, the file a flag or the variable names,
    /// then muru.serve.toml.
    pub secrets: crate::secret_bindings::Bindings,
    /// The named tunnel the uppermost serve file with a
    /// `[serve.tunnel]` table asks for (section 13.18); none without
    /// one.
    pub tunnel: Option<crate::serve_tunnel::Planned>,
    /// What the serve files set in place of the project's settings,
    /// when one is read.
    pub overlay: Option<Overlay>,
    /// The serve files read, each over the one before it.
    pub files: Vec<PathBuf>,
    /// Lines as JSON objects.
    pub json: bool,
    /// The spool's quota in bytes, under the limits read at start.
    pub spool_quota: u64,
    /// How the spool's quota follows the limits.
    pub spool: SpoolRule,
    /// Whose forwarding headers the edge applies.
    pub trust: muru_edge::proxy::Trust,
    /// The delay and budget of the stop SIGTERM starts.
    pub shutdown: muru_controller::shutdown::Policy,
    /// The container's cgroup limits as read at start, which the run
    /// reads again at every memory check (sections 7.7 and 13.9).
    pub limits: Option<Limits>,
    /// The data and static directories named (issues 849 and 850).
    pub places: crate::places::ServeDirs,
    /// Where the project's named places are and what its vars are set
    /// to (issues 1030 and 1042): the serve table's, the serve file's
    /// over them, the `MURU_SERVE_PLACE_NAME` and `MURU_SERVE_VAR_NAME`
    /// variables over those, and `--place` and `--var` over all three.
    pub given: crate::places::Given,
    /// The commit the image was built from, which `${app:revision}`
    /// stands for (issue 1246): `--metadata commit=COMMIT`, else the
    /// `MURU_SERVE_METADATA_COMMIT` variable; none when neither gives
    /// one.
    pub revision: Option<String>,
    /// What was read from the container's limits, a line each, for the
    /// start and `--print-config`.
    pub start_lines: Vec<String>,
}

/// The settings of the serve file that take the place of the project's
/// own where the application is loaded (ADR 0108), as muru.local.toml's
/// do for a development run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Overlay {
    /// The uppermost file read.
    pub path: PathBuf,
    /// The files' instrumentation modules, the uppermost file's first,
    /// which come before the project's.
    pub instrumentation: Vec<muru_config::Instrumentation>,
    /// `tracing`, of the uppermost file that sets it.
    pub tracing: Option<muru_config::Tracing>,
    /// The file that sets `tracing`.
    pub tracing_from: Option<PathBuf>,
    /// `lazy_imports`, of the uppermost file that sets it.
    pub lazy_imports: Option<bool>,
    /// The file that sets `lazy_imports`.
    pub lazy_imports_from: Option<PathBuf>,
    /// `import_report`, of the uppermost file that sets it.
    pub import_report: Option<bool>,
    /// The file that sets `import_report`.
    pub import_report_from: Option<PathBuf>,
}

impl Overlay {
    /// What the serve files set between them, each file over the one
    /// before it; none when no file is read.
    fn of(files: &[(PathBuf, muru_config::ServeFile)]) -> Option<Overlay> {
        let (path, _) = files.last()?;

        let mut overlay = Overlay {
            path: path.clone(),
            ..Overlay::default()
        };

        for (path, file) in files.iter().rev() {
            overlay
                .instrumentation
                .extend(file.instrumentation.iter().cloned());

            if overlay.tracing.is_none() && file.tracing.is_some() {
                overlay.tracing.clone_from(&file.tracing);
                overlay.tracing_from = Some(path.clone());
            }

            if overlay.lazy_imports.is_none() && file.lazy_imports.is_some() {
                overlay.lazy_imports = file.lazy_imports;
                overlay.lazy_imports_from = Some(path.clone());
            }

            if overlay.import_report.is_none() && file.import_report.is_some() {
                overlay.import_report = file.import_report;
                overlay.import_report_from = Some(path.clone());
            }
        }

        Some(overlay)
    }
}

impl Mode {
    /// The line naming the interpreter serve found (issue 1170), with
    /// what named it: the run beneath is given every setting as
    /// `--python`, which is the flag only when the flag was typed.
    pub fn interpreter(&self, python: &muru_provision::Resolved) -> String {
        let said = python.describe();

        match &self.python_from {
            Some(from) => said.replace("from --python", &format!("from {from}")),
            None => said,
        }
    }

    /// The container's cgroup directory.
    pub fn cgroup(&self) -> Option<PathBuf> {
        self.limits.as_ref().map(|limits| limits.dir.clone())
    }
}

/// How the request body spool's quota follows the container's limits
/// (section 13.9).
#[derive(Debug, Clone)]
pub struct SpoolRule {
    /// The quota set, or the default.
    pub spool_quota: u64,
    /// Whether the quota was set, rather than taken from the default.
    pub spool_quota_set: bool,
    /// Whether the run directory, and so the spool, is held in memory,
    /// on a tmpfs or ramfs, where its files count against `memory.max`.
    pub spool_in_memory: bool,
    /// The run directory.
    pub run_dir: PathBuf,
}

impl SpoolRule {
    /// The spool's quota under `limits`, with what to say of it: in
    /// memory under a memory limit the quota is the headroom unless one
    /// was set, and one set above the headroom is kept with a warning.
    pub fn spool_quota_under(&self, limits: Option<&Limits>) -> (u64, Option<String>) {
        let headroom = limits.and_then(Limits::headroom);

        let (true, Some(headroom)) = (self.spool_in_memory, headroom) else {
            return (self.spool_quota, None);
        };

        let place = self.run_dir.display();

        if !self.spool_quota_set {
            return (
                headroom,
                Some(format!(
                    "request bodies are spooled to memory under {place}, so their quota is the \
                     headroom, {}",
                    muru_config::format_size_approx(headroom)
                )),
            );
        }

        let note = (self.spool_quota > headroom).then(|| {
            format!(
                "warning: request bodies are spooled to memory under {place}, and their quota \
                 of {} is more than the headroom of {}; see {}",
                muru_config::format_size_approx(self.spool_quota),
                muru_config::format_size_approx(headroom),
                muru_controller::cgroup::GUIDE
            )
        });

        (self.spool_quota, note)
    }
}

/// A clap parser for `muructl run`'s arguments alone, which `serve` fills
/// from its settings.
#[derive(Parser)]
struct RunOnly {
    #[command(flatten)]
    args: crate::RunArgs,
}

/// The commit `--metadata commit=COMMIT` gives, the last one given,
/// else the `MURU_SERVE_METADATA_COMMIT` variable's (issue 1246); an
/// empty one is none. A key that is not `commit` is refused, since
/// nothing is recorded where there are no releases to record it with.
fn revision(
    flags: &[(String, String)],
    read: &impl Fn(&str) -> Option<String>,
) -> anyhow::Result<Option<String>> {
    if let Some((key, _)) = flags.iter().find(|(key, _)| key != "commit") {
        anyhow::bail!("--metadata {key}: muructl serve takes commit=COMMIT alone");
    }

    let commit = match flags.last() {
        Some((_, commit)) => Some(commit.clone()),
        None => read(&format!("{ENV_PREFIX}METADATA_COMMIT")),
    };

    Ok(commit
        .map(|commit| commit.trim().to_owned())
        .filter(|commit| !commit.is_empty()))
}

/// Run `muructl serve`.
pub async fn serve(args: ServeArgs) -> anyhow::Result<()> {
    // Section 13.9: every line goes to standard output, a failure to
    // start included, in the format asked for.

    muru_common::log::one_stream(true);

    let limits = Limits::read();

    let result = match prepare(&args, limits.as_ref(), |name| std::env::var(name).ok()) {
        Ok((run_args, mode, layered)) if args.print_config => {
            // The interpreter is found as the start would find it, so
            // one serve could not use is refused here in the same words.

            crate::resolve_for(&run_args, Some(&mode)).and_then(|resolved| {
                let python = crate::interpreter(&run_args, &resolved, false)?;
                let mut settings = report(&layered, &mode);
                settings.trailer.insert(
                    0,
                    format!("The interpreter is {}.", mode.interpreter(&python)),
                );
                print!(
                    "{}",
                    crate::print_config::for_serve(&run_args, &resolved, settings)
                );
                Ok(())
            })
        }
        Ok((run_args, mode, layered)) => {
            muru_common::log::json_lines(mode.json);

            if let Some(raised) = crate::OPEN_FILES_RAISED.get() {
                crate::open_files_raised(*raised);
            }

            for line in &mode.start_lines {
                muru_common::muru_println!("{line}");
            }

            let settings = report(&layered, &mode);
            crate::run_with(run_args, Some(mode), Some(settings), None).await
        }
        Err(error) => Err(error),
    };

    if let Err(error) = &result {
        muru_common::muru_println!("error: {error:#}");
        std::process::exit(1);
    }

    result
}

/// The file a flag or MURU_SERVE_CONFIG names, of one deployment's
/// settings laid over the project's (section 13.9, ADR 0108). A relative
/// path is taken from the directory the command runs in.
pub fn serve_file(flag: Option<&Path>, read: &impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    flag.map(Path::to_path_buf)
        .or_else(|| {
            read("MURU_SERVE_CONFIG")
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
        })
        .map(|path| std::path::absolute(&path).unwrap_or(path))
}

/// The file of the image's settings, committed beside the project and
/// read with no flag or variable (issue 1199).
pub const PROJECT_SERVE_FILE: &str = "muru.serve.toml";

/// The serve files, each read over the one before it: the project's
/// `muru.serve.toml` when it has one, then the file a flag or the
/// variable names.
fn read_serve_files(
    project: &Path,
    flag: Option<&Path>,
    read: &impl Fn(&str) -> Option<String>,
) -> anyhow::Result<Vec<(PathBuf, muru_config::ServeFile)>> {
    let committed = project.join(PROJECT_SERVE_FILE);
    let committed = committed
        .is_file()
        .then(|| std::path::absolute(&committed).unwrap_or(committed));
    let mut files = Vec::new();

    for path in committed.into_iter().chain(serve_file(flag, read)) {
        let file = muru_config::load_serve_file(&path)?;
        files.push((path, file));
    }

    Ok(files)
}

/// The client classes of the serve files as levels (issue 1172), the
/// highest first: the last file read is the operator's, whose classes
/// are tried first and replace those of the same name below. A list
/// file is taken from the directory of the file that names it.
fn class_levels(
    project: &Path,
    files: &[(PathBuf, muru_config::ServeFile)],
) -> Vec<muru_controller::clients::Level> {
    let committed = project.join(PROJECT_SERVE_FILE);
    let committed = std::path::absolute(&committed).unwrap_or(committed);

    files
        .iter()
        .rev()
        .filter(|(_, file)| !file.client_class.is_empty())
        .map(|(path, file)| {
            let named = if *path == committed {
                PROJECT_SERVE_FILE.to_owned()
            } else {
                format!("the serve file {}", path.display())
            };

            muru_controller::clients::Level {
                classes: file.client_class.clone(),
                directory: path
                    .parent()
                    .map_or_else(|| PathBuf::from("."), Path::to_path_buf),
                definition: format!("the definition in {named}"),
                by: named,
            }
        })
        .collect()
}

/// The request filters of the serve files (section 11.2): those of the
/// file a flag or the variable names are the operator's, and those of
/// muru.serve.toml the application's.
#[derive(Debug, Clone, Default)]
pub struct ServeFilters {
    /// The operator's.
    pub operator: Vec<muru_common::filters::Filter>,
    /// The application's.
    pub application: Vec<muru_common::filters::Filter>,
    /// The name of the operator's file, for what is said of them.
    pub file: String,
}

impl ServeFilters {
    fn of(project: &Path, files: &[(PathBuf, muru_config::ServeFile)]) -> anyhow::Result<Self> {
        use muru_common::filters::Level;

        let committed = project.join(PROJECT_SERVE_FILE);
        let committed = std::path::absolute(&committed).unwrap_or(committed);
        let mut filters = Self::default();

        for (path, file) in files {
            let read = |level| {
                muru_config::read_request_filters(&file.request_filter, level)
                    .map_err(|error| anyhow::anyhow!("{}: {error}", path.display()))
            };

            if *path == committed {
                filters.application = read(Level::Application)?;
            } else {
                filters.operator = read(Level::Operator)?;
                filters.file = format!("the serve file {}", path.display());
            }
        }

        Ok(filters)
    }
}

/// What serve binds the project's secrets to (issue 1185), the highest
/// layer first: the options, the `MURU_SERVE_SECRET_NAME` variables, the
/// file a flag or the variable names, then muru.serve.toml. A relative
/// file is taken from the directory of the file that names it.
pub fn secret_bindings(
    project: &Path,
    files: &[(PathBuf, muru_config::ServeFile)],
    options: &[String],
) -> anyhow::Result<crate::secret_bindings::Bindings> {
    let committed = project.join(PROJECT_SERVE_FILE);
    let committed = std::path::absolute(&committed).unwrap_or(committed);
    let mut bindings =
        crate::secret_bindings::Bindings::new(&format!("{PROJECT_SERVE_FILE} [secrets]"));
    bindings.options(options).map_err(anyhow::Error::msg)?;
    bindings.variables().map_err(anyhow::Error::msg)?;

    for (path, file) in files.iter().rev() {
        let named = if *path == committed {
            PROJECT_SERVE_FILE.to_owned()
        } else {
            format!("the serve file {}", path.display())
        };

        bindings.layer(
            &file.secrets,
            path.parent().unwrap_or_else(|| Path::new(".")),
            &named,
        );
    }

    Ok(bindings)
}

/// The warnings of a start (issue 1199): a muru.local.toml in the
/// project, which serve never reads and a `COPY .` may have carried into
/// the image, and a start that is not in a container.
fn start_warnings(project: &Path, in_container: bool) -> Vec<String> {
    let mut warnings = Vec::new();
    let local = project.join(muru_config::LOCAL_FILE);

    if local.is_file() {
        warnings.push(format!(
            "warning: {} is not read by muructl serve; it holds one machine's settings for \
             muructl run, so keep it out of the image",
            local.display()
        ));
    }

    if !in_container {
        warnings.push(
            "warning: muructl serve is not running in a container, which is what it is for; \
             use muructl run for development and the daemon to serve on a machine"
                .to_owned(),
        );
    }

    warnings
}

/// How a table of the serve file is named, as `[serve] in FILE`.
fn in_serve_file(table: &str, file: &Path) -> String {
    format!("{table} in {}", file.display())
}

/// The settings every layer beneath the flags gives (ADR 0108): the
/// serve table of the project's settings, the serve file, then the
/// environment.
fn below_flags(
    project: &Path,
    table: Option<&(PathBuf, muru_config::ToolMuru)>,
    files: &[(PathBuf, muru_config::ServeFile)],
    read: &impl Fn(&str) -> Option<String>,
) -> anyhow::Result<Layered> {
    let mut layered = Layered::default();

    if let Some((path, tool)) = table
        && let Some(serve) = &tool.serve
    {
        // The project's serve table is committed with it, so its static
        // entries name directories in the project alone.

        let source = crate::print_config::table_name(Some(path), "serve.static");
        muru_config::check_release_static(&serve.static_dirs, project)
            .map_err(|error| anyhow::anyhow!("{source}: {error}"))?;
        layered.statics = crate::statics::Laid::of(&serve.static_dirs, &source, false);

        layered.lay(
            from_table(serve),
            &crate::print_config::table_name(Some(path), "serve"),
            true,
        )?;

        layered.project_lists = crate::ProjectLists {
            include: layered.values.contains_key("access_log"),
            exclude: layered.list("access_log_exclude").len(),
        };
    }

    for (path, file) in files {
        layered.statics.over(&crate::statics::Laid::of(
            &file.static_dirs,
            &in_serve_file("[[static]]", path),
            true,
        ));
        layered.lay(
            from_table(&file.serve),
            &in_serve_file("[serve]", path),
            true,
        )?;

        // Section 4.6: the operator's caps on what the application may
        // ask, which the options and the variables that set a cap lie
        // over: the two sizes, and the four request timeouts by the
        // names --timeout gives them.

        if let Some(limits) = &file.serve.limits {
            let mut layer = BTreeMap::new();
            let mut timeouts = Vec::new();

            for (key, value) in limits.entries() {
                match muru_config::REQUEST_TIMEOUT_NAMES
                    .iter()
                    .find(|(_, long)| *long == key)
                {
                    Some((name, _)) => timeouts.push(format!("{name}={value}")),
                    None => {
                        layer.insert(key, Value::Text(value.to_owned()));
                    }
                }
            }

            if !timeouts.is_empty() {
                layer.insert("timeout", Value::List(timeouts));
            }

            layered.lay(layer, &in_serve_file("[serve.limits]", path), true)?;
        }
    }

    layered.lay_environment(read)?;
    Ok(layered)
}

impl Layered {
    /// Lay the environment's settings, each named by its variable, with
    /// the run directory `MURU_RUN_DIR` names when serve's own variable
    /// names none.
    fn lay_environment(&mut self, read: &impl Fn(&str) -> Option<String>) -> anyhow::Result<()> {
        for (key, value) in from_environment(read)? {
            let variable = format!("{ENV_PREFIX}{}", key.to_ascii_uppercase());
            self.lay([(key, value)].into(), &variable, false)?;
        }

        if !self.values.contains_key("run_dir")
            && let Some(dir) = read("MURU_RUN_DIR").filter(|dir| !dir.is_empty())
        {
            self.values
                .insert("run_dir", (Value::Text(dir), "MURU_RUN_DIR".to_owned()));
        }

        Ok(())
    }
}

/// Section 13.9: the interpreter the settings name, else the image
/// contract's, /app/.venv, when nothing nearer names one: an active
/// virtual environment or the project's own .venv, which muructl run
/// looks at next.
fn python_setting(
    layered: &Layered,
    project: &Path,
    read: &impl Fn(&str) -> Option<String>,
) -> Option<String> {
    layered.text("python").map(str::to_owned).or_else(|| {
        let app_venv = Path::new("/app/.venv/bin/python");
        let nearer = read("VIRTUAL_ENV").is_some() || project.join(".venv").is_dir();
        (!nearer && app_venv.exists()).then(|| app_venv.display().to_string())
    })
}

/// Issue 1105: the runtime directory the build record of the
/// environment serve runs with names, laid beneath every setting, so an
/// image built with `muructl build --runtime-dir` needs no setting to
/// find its runtime library. The environment is the one the interpreter
/// setting names, else the active one, else the project's `.venv`.
fn with_build_record(
    layered: &mut Layered,
    project: &Path,
    read: &impl Fn(&str) -> Option<String>,
) -> anyhow::Result<()> {
    if layered.text("runtime_dir").is_some() {
        return Ok(());
    }

    let environment = match python_setting(layered, project, read) {
        Some(text) => match muru_provision::Python::parse(&text, project) {
            muru_provision::Python::Path(python) => python
                .parent()
                .and_then(Path::parent)
                .map(Path::to_path_buf),
            muru_provision::Python::Request(_) => None,
        },
        None => Some(
            read("VIRTUAL_ENV")
                .filter(|venv| !venv.is_empty())
                .map_or_else(|| project.join(".venv"), PathBuf::from),
        ),
    };

    let Some(environment) = environment else {
        return Ok(());
    };

    let record = muru_provision::Record::read(&environment).map_err(anyhow::Error::msg)?;

    if let Some(dir) = record.and_then(|record| record.runtime_dir) {
        layered.values.insert(
            "runtime_dir",
            (
                Value::Text(dir.display().to_string()),
                format!(
                    "the build record {}",
                    muru_provision::record::path(&environment).display()
                ),
            ),
        );
    }

    Ok(())
}

/// Issue 1162: the run and runtime directories, made absolute where the
/// settings are read, whichever of the flag, the variable or a build
/// record gave them. A relative one is taken from the
/// directory the command runs in, as the daemon's location options are.
/// The host and the project's commands run in the project, and another
/// muructl reads what serve records from its own directory, so a path
/// kept as typed would name a different directory for each.
fn absolute_directories(layered: &mut Layered) {
    for key in ["run_dir", "runtime_dir"] {
        let Some((Value::Text(text), _)) = layered.values.get_mut(key) else {
            continue;
        };

        if !text.is_empty()
            && Path::new(text.as_str()).is_relative()
            && let Ok(path) = std::path::absolute(text.as_str())
        {
            *text = path.display().to_string();
        }
    }
}

/// What a command run for the project takes from where `serve` takes
/// its settings (section 9.12), so a Job and a Deployment made from one
/// image and environment find the same project, interpreter and runtime
/// library. None of the three is a key of a file, so no file is read
/// for them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSettings {
    /// The project directory.
    pub project: PathBuf,
    /// The interpreter a setting names, or the image contract's.
    pub python: Option<String>,
    /// The image's runtime directory, when a setting names one.
    pub runtime_dir: Option<PathBuf>,
}

/// What `muructl serve` takes for an application's places and clean
/// environment from its settings, the serve table, the serve file and
/// the `MURU_SERVE_` variables, for a command run on its own that takes
/// its way.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServeWay {
    /// The data and static directories named.
    pub places: crate::places::ServeDirs,
    /// Whether the command starts from a clean environment (issue 1052).
    pub clean_env: bool,
    /// What a clean environment lets through.
    pub pass_env: Vec<String>,
    /// Each serve file's `[places]` and `[vars]`, with its path, each
    /// over the one before it.
    pub files: Vec<(PathBuf, crate::places::Tables)>,
}

/// What serve binds the project's secrets to, for a command that takes
/// its way (issue 1185): the variables, the serve file `config` or
/// `MURU_SERVE_CONFIG` names, then muru.serve.toml.
pub fn command_secrets(
    project: &Path,
    config: Option<&Path>,
    read: impl Fn(&str) -> Option<String>,
) -> anyhow::Result<crate::secret_bindings::Bindings> {
    let files = read_serve_files(project, config, &read)?;
    secret_bindings(project, &files, &[])
}

/// The settings a command takes: each flag, else what `serve` would use.
pub fn command_settings(
    chdir: Option<&Path>,
    python: Option<&str>,
    runtime_dir: Option<&Path>,
    read: impl Fn(&str) -> Option<String>,
) -> anyhow::Result<CommandSettings> {
    let project = chdir
        .map(Path::to_path_buf)
        .or_else(|| read("MURU_SERVE_CHDIR").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."));
    let mut layered = Layered::default();
    layered.lay_environment(&read)?;
    let mut flags = BTreeMap::new();

    if let Some(python) = python {
        flags.insert("python", Value::Text(python.to_owned()));
    }

    if let Some(dir) = runtime_dir {
        flags.insert("runtime_dir", Value::Text(dir.display().to_string()));
    }

    layered.lay(flags, "command line", false)?;
    absolute_directories(&mut layered);

    Ok(CommandSettings {
        python: python_setting(&layered, &project, &read),
        runtime_dir: layered.text("runtime_dir").map(PathBuf::from),
        project,
    })
}

/// Issue 1105: serve's places and clean environment, as serve lays them
/// beneath its flags, for a command that takes its way: the project's
/// serve table, the serve file `config` or `MURU_SERVE_CONFIG` names
/// (issue 1158) and the variables.
pub fn serve_way(
    project: &Path,
    table: Option<&(PathBuf, muru_config::ToolMuru)>,
    config: Option<&Path>,
    read: impl Fn(&str) -> Option<String>,
) -> anyhow::Result<ServeWay> {
    let files = read_serve_files(project, config, &read)?;
    let layered = below_flags(project, table, &files, &read)?;
    let text = |key: &str| layered.text(key).map(str::to_owned);

    Ok(ServeWay {
        places: crate::places::ServeDirs {
            data: text("data_dir"),
            media: text("media_dir"),
            uploads: text("uploads_dir"),
            static_dir: text("static_dir"),
        },
        clean_env: layered.flag("clean_env"),
        pass_env: layered.list("pass_env").to_vec(),
        files: files
            .into_iter()
            .map(|(path, file)| {
                (
                    path,
                    crate::places::Tables {
                        places: file.places,
                        vars: file.vars,
                    },
                )
            })
            .collect(),
    })
}

/// Lay the settings, check them, and turn them into `muructl run`'s
/// arguments with what is `serve`'s own beside them.
fn prepare(
    args: &ServeArgs,
    limits: Option<&Limits>,
    read: impl Fn(&str) -> Option<String>,
) -> anyhow::Result<(crate::RunArgs, Mode, Layered)> {
    // The project is found before its tables are read, from the argument
    // or --chdir as muructl run finds it.

    let app = args.app.clone().or_else(|| read("MURU_SERVE_ENTRYPOINT"));
    let chdir = args
        .chdir
        .clone()
        .or_else(|| read("MURU_SERVE_CHDIR").map(PathBuf::from));

    let project = match app.as_deref() {
        Some(app) if Path::new(app).is_dir() => PathBuf::from(app),
        _ => chdir.clone().unwrap_or_else(|| PathBuf::from(".")),
    };

    let table = muru_config::load_project(&project)?;
    let files = read_serve_files(&project, args.config.as_deref(), &read)?;
    let mut layered = below_flags(&project, table.as_ref(), &files, &read)?;
    layered.lay(from_flags(args), "command line", false)?;
    with_build_record(&mut layered, &project, &read)?;
    absolute_directories(&mut layered);

    // An entrypoint from a layer is the argument, unless the argument is
    // the project directory.

    let entrypoint = match app.as_deref() {
        Some(app) if Path::new(app).is_dir() => None,
        _ => layered.text("entrypoint").map(str::to_owned),
    };

    let (listen, listen_socket) = listener(&layered)?;

    let admin_listen = match layered.text("admin_listen").unwrap_or(DEFAULT_ADMIN_LISTEN) {
        "off" => None,
        address => Some(
            muru_config::listen::tcp(address)
                .with_context(|| "--admin-listen takes IP:PORT or off")?,
        ),
    };

    let min_ready = match layered.text("min_ready") {
        Some(text) => text
            .parse::<usize>()
            .ok()
            .filter(|count| *count >= 1)
            .with_context(|| format!("--min-ready {text:?} is not a number of at least 1"))?,
        None => 1,
    };

    let json = match layered.text("log_format").unwrap_or("text") {
        "text" => false,
        "json" => true,
        other => anyhow::bail!("--log-format {other:?} is not text or json"),
    };

    let spool_quota = match layered.text("spool_quota") {
        Some(text) => muru_config::parse_size(text)
            .map_err(|error| anyhow::anyhow!("--spool-quota {error}"))?,
        None => DEFAULT_SPOOL_QUOTA,
    };

    // The worker count is the configuration's, never the container's
    // (ADR 0061).

    if let Some(text) = layered.text("processes")
        && text.parse::<usize>().is_err()
    {
        anyhow::bail!("--processes {text:?} is not a number of workers");
    }

    // Section 13.9: the limits read are reported, and nothing is sized
    // from them. The spool counts against memory.max when the run
    // directory is held in memory.

    let run_dir = PathBuf::from(layered.text("run_dir").unwrap_or(DEFAULT_RUN_DIR));
    let mut start_lines = Vec::new();

    if let Some(limits) = limits {
        start_lines.push(format!("container limits: {}", limits.describe()));
    }

    start_lines.extend(start_warnings(
        &project,
        muru_controller::diagnostics::facts::in_container(),
    ));

    // Loopback peers' forwarding headers are applied unless proxies are
    // named. A named proxy gets the same header types, since serve has no
    // `headers` setting, and a proxy's connection share besides.

    let trust = match layered.list("trusted_proxy") {
        [] => muru_edge::proxy::Trust::loopback(),
        trusted => {
            let table = muru_config::Proxy {
                trusted: trusted.to_vec(),
                headers: muru_config::PROXY_HEADERS[..6]
                    .iter()
                    .map(|header| (*header).to_owned())
                    .collect(),
                ..Default::default()
            };
            muru_edge::proxy::Trust::from_snapshot(&muru_controller::daemon::proxy_message(&table))
                .map_err(|error| anyhow::anyhow!("--trusted-proxy {error}"))?
        }
    };

    // Section 13.3: the daemon's [shutdown] table, checked the same way,
    // always shutting down since serve is the container's main process.

    let shutdown = muru_controller::shutdown::Policy::from_table(
        Some(&muru_config::Shutdown {
            on_sigterm: Some("shutdown".to_owned()),
            delay: layered.text("shutdown_delay").map(str::to_owned),
            budget: layered.text("shutdown_budget").map(str::to_owned),
        }),
        true,
    )
    .map_err(|error| anyhow::anyhow!("shutdown_{error}"))?;

    let mode = Mode {
        admin_listen,
        listen_socket,
        admin_status: layered.flag("admin_status"),
        min_ready,
        run_dir: run_dir.clone(),
        runtime_dir: PathBuf::from(layered.text("runtime_dir").unwrap_or(DEFAULT_RUNTIME_DIR)),
        python_from: layered
            .values
            .get("python")
            .map(|(_, source)| source.clone())
            .filter(|source| source != "command line"),
        runtime_dir_from: layered.values.get("runtime_dir").map(|(_, source)| {
            if source == "command line" {
                "--runtime-dir".to_owned()
            } else {
                source.clone()
            }
        }),
        json,
        spool_quota,
        spool: SpoolRule {
            spool_quota,
            spool_quota_set: layered.text("spool_quota").is_some(),
            spool_in_memory: muru_common::mounts::in_memory(&run_dir),
            run_dir: run_dir.clone(),
        },
        trust,
        shutdown,
        limits: limits.cloned(),
        places: crate::places::ServeDirs {
            data: layered.text("data_dir").map(str::to_owned),
            media: layered.text("media_dir").map(str::to_owned),
            uploads: layered.text("uploads_dir").map(str::to_owned),
            static_dir: layered.text("static_dir").map(str::to_owned),
        },
        statics: layered.statics.clone(),
        classes: class_levels(&project, &files),
        filters: ServeFilters::of(&project, &files)?,
        secrets: secret_bindings(&project, &files, &args.secrets)?,
        tunnel: crate::serve_tunnel::Planned::of(&files, &run_dir)?,
        overlay: Overlay::of(&files),
        files: files.iter().map(|(path, _)| path.clone()).collect(),
        revision: revision(&args.metadata, &read)?,
        given: crate::places::serve_given(
            &project,
            &table
                .as_ref()
                .and_then(|(_, table)| table.serve.as_ref())
                .map(|serve| crate::places::Tables {
                    places: serve.places.clone(),
                    vars: serve.vars.clone(),
                })
                .unwrap_or_default(),
            &files
                .iter()
                .map(|(path, file)| {
                    (
                        path.clone(),
                        crate::places::Tables {
                            places: file.places.clone(),
                            vars: file.vars.clone(),
                        },
                    )
                })
                .collect::<Vec<_>>(),
            &crate::places::Tables::of_serve_variables(std::env::vars()),
            &crate::places::Tables::of_flags(&args.places, &args.vars),
        )?,
        start_lines,
    };

    // The spool's quota from the headroom, when it is held in memory.

    let mut mode = mode;
    let (quota, note) = mode.spool.spool_quota_under(limits);
    mode.spool_quota = quota;
    mode.start_lines.extend(note);

    // muructl run's arguments: production behaviors on, nothing built,
    // no dashboard, no reload.

    let mut argv: Vec<String> = vec!["muructl".to_owned()];

    match (&app, &entrypoint) {
        (Some(app), _) if Path::new(app).is_dir() => argv.push(app.clone()),
        (_, Some(entrypoint)) => argv.push(entrypoint.clone()),
        _ => {}
    }

    if let Some(chdir) = &chdir
        && !app.as_deref().is_some_and(|app| Path::new(app).is_dir())
    {
        argv.extend(["--chdir".to_owned(), chdir.display().to_string()]);
    }

    // Which of the project's services run, for the run that serves.

    if !layered.list("services").is_empty() {
        argv.extend(["--services".to_owned(), layered.list("services").join(",")]);
    }

    argv.extend(
        [
            "--public",
            "--no-reload",
            "--build",
            "never",
            "--dashboard",
            "off",
            "--bind",
        ]
        .map(str::to_owned),
    );
    argv.push(listen.to_string());

    for (key, flag) in [
        ("name", "--name"),
        ("interface", "--interface"),
        ("threads", "--threads"),
        ("sync_threads", "--sync-threads"),
        ("loop", "--loop"),
        ("concurrency", "--concurrency"),
        ("switch_interval", "--switch-interval"),
        ("preload", "--preload"),
        ("hooks", "--hooks"),
        ("max_body_size", "--max-body-size"),
        ("websocket_max_message_size", "--websocket-max-message-size"),
        ("max_requests", "--max-requests"),
        ("max_lifetime", "--max-lifetime"),
        ("max_surge", "--max-surge"),
        ("max_unavailable", "--max-unavailable"),
        ("max_connections", "--max-connections"),
        ("max_connections_per_client", "--max-connections-per-client"),
        ("max_queued_requests", "--max-queued-requests"),
        (
            "max_requests_per_connection",
            "--max-requests-per-connection",
        ),
    ] {
        if let Some(value) = layered.text(key) {
            argv.extend([flag.to_owned(), value.to_owned()]);
        }
    }

    if let Some(count) = layered.text("processes") {
        argv.extend(["--processes".to_owned(), count.to_owned()]);
    }

    match layered.text("access_log_query").unwrap_or("keep") {
        what @ ("keep" | "mask" | "drop") => {
            argv.extend(["--access-log-query".to_owned(), what.to_owned()]);
        }
        other => anyhow::bail!("--access-log-query {other:?} is not keep, mask or drop"),
    }

    for (key, flag) in [
        ("timeout", "--timeout"),
        ("memory", "--memory"),
        ("pass_env", "--pass-env"),
    ] {
        for item in layered.list(key) {
            argv.extend([flag.to_owned(), item.clone()]);
        }
    }

    for (key, flag) in [
        ("factory", "--factory"),
        ("no_compression", "--no-compression"),
        ("no_request_cpu", "--no-request-cpu"),
        ("timestamps", "--timestamps"),
        ("clean_env", "--clean-env"),
    ] {
        if layered.flag(key) {
            argv.push(flag.to_owned());
        }
    }

    // Section 13.9: the image contract's interpreter, /app/.venv among
    // the places muructl run looks, when nothing nearer names one.

    if let Some(python) = python_setting(&layered, &project, &read) {
        if layered.text("python").is_none() {
            mode.python_from = Some("the image's /app/.venv".to_owned());
        }

        argv.extend(["--python".to_owned(), python]);
    }

    let mut run_args = RunOnly::try_parse_from(&argv)
        .map(|parsed| parsed.args)
        .map_err(|error| anyhow::anyhow!("{}", error.to_string().trim()))?;

    // Issue 1262: the caps reach the run as options whatever layer set
    // them, so the layer of each goes with them, for the status.

    run_args.cap_sources = layered.cap_sources();
    run_args.project_lists = layered.project_lists;

    // The lists of request filters go as they are, since an entry may
    // have a comma in it, which an option would take for two.

    if let Some((Value::List(include), source)) = layered.values.get("access_log") {
        muru_config::check_access_log(Some(include), &[])
            .map_err(|error| anyhow::anyhow!("{source}: {error}"))?;
        run_args.access_log = Some(include.clone());
    }

    if let Some((Value::List(exclude), source)) = layered.values.get("access_log_exclude") {
        muru_config::check_access_log(None, exclude)
            .map_err(|error| anyhow::anyhow!("{source}: {error}"))?;
        run_args.access_log_exclude.clone_from(exclude);
    }

    Ok((run_args, mode, layered))
}

/// The settings that say where this process runs and with which
/// interpreter (issues 1158 and 1169): flags and variables, with no key
/// in the serve table and no row in the table `--print-config` prints.
const NOT_TABLE_KEYS: &[&str] = &["python", "run_dir", "runtime_dir"];

/// The application's settings among serve's keys, which the report
/// writes at the top level, where the project's file has them.
const APPLICATION_KEYS: &[&str] = &[
    "entrypoint",
    "interface",
    "factory",
    "processes",
    "threads",
    "sync_threads",
    "loop",
    "concurrency",
    "switch_interval",
    "preload",
    "hooks",
    "max_requests",
    "max_lifetime",
    "max_surge",
    "max_unavailable",
];

/// Serve's flags that turn a setting off, each with the table's key,
/// which says whether it is on.
const NEGATED: &[(&str, &str)] = &[
    ("no_compression", "compression"),
    ("no_request_cpu", "request_cpu"),
];

/// Serve's keys whose values are numbers, which a layer holds as text.
const NUMBER_KEYS: &[&str] = &[
    "min_ready",
    "max_connections",
    "max_connections_per_client",
    "max_queued_requests",
    "max_requests_per_connection",
];

/// `--print-config`: what serve's layers add to the report of the
/// settings that would be used. Each of serve's own settings is written
/// with where it came from, or its default when it has one, and what
/// serve worked out from the container follows.
fn report(layered: &Layered, mode: &Mode) -> crate::print_config::Serve {
    use crate::print_config::Row;

    let defaults: BTreeMap<&str, toml::Value> = [
        ("listen", DEFAULT_LISTEN.into()),
        ("admin_listen", DEFAULT_ADMIN_LISTEN.into()),
        ("admin_status", false.into()),
        ("min_ready", 1.into()),
        ("compression", true.into()),
        ("request_cpu", true.into()),
        ("access_log", "all".into()),
        ("access_log_query", "keep".into()),
        ("log_format", "text".into()),
        ("timestamps", false.into()),
        ("clean_env", false.into()),
        ("static_dir", muru_config::places::SERVE_STATIC_DIR.into()),
        (
            "spool_quota",
            muru_config::format_size(DEFAULT_SPOOL_QUOTA).into(),
        ),
        ("shutdown_delay", "0s".into()),
    ]
    .into_iter()
    .collect();

    let mut rows = Vec::new();

    for (key, _) in KEYS {
        if APPLICATION_KEYS.contains(key) || NOT_TABLE_KEYS.contains(key) || *key == "static" {
            continue;
        }

        // The table says compression = true where the flag says
        // --no-compression.

        let negated = NEGATED.iter().find(|(flag, _)| flag == key);
        let name = negated.map_or(*key, |(_, name)| *name);

        let row = match layered.values.get(key) {
            Some((value, source)) => {
                let value = match value {
                    Value::Flag(on) if negated.is_some() => toml::Value::Boolean(!on),
                    Value::Flag(on) => toml::Value::Boolean(*on),
                    Value::List(items) if *key == "access_log" && items.len() == 1 => {
                        items[0].clone().into()
                    }
                    Value::List(items) => items.clone().into(),
                    Value::Text(text) => match text.parse::<i64>() {
                        Ok(number) if NUMBER_KEYS.contains(key) => number.into(),
                        _ => text.clone().into(),
                    },
                };

                Row::new(name, value, source)
            }
            None => defaults
                .get(name)
                .and_then(|value| Row::new(name, value, "default")),
        };

        rows.extend(row);
    }

    // Issue 1169: the run and runtime directories are no keys of the
    // table, so each is a line after it, with what named it.

    let location = |what: &str, key: &str, dir: &Path| {
        let from = layered
            .values
            .get(key)
            .map_or("default", |(_, source)| source.as_str());

        format!("The {what} directory is {} ({from}).", dir.display())
    };

    let mut trailer = vec![
        location("run", "run_dir", &mode.run_dir),
        location("runtime", "runtime_dir", &mode.runtime_dir),
        mode.shutdown.describe(),
    ];

    trailer.extend(mode.start_lines.iter().cloned());

    // Issue 1052: a list that is given and not applied is said.

    trailer.extend(
        crate::clean_env::Start {
            clean: layered.flag("clean_env"),
            pass: layered.list("pass_env").to_vec(),
            serve: true,
        }
        .not_applied(),
    );

    crate::print_config::Serve {
        rows,
        set: APPLICATION_KEYS
            .iter()
            .filter_map(|key| {
                layered
                    .values
                    .get(key)
                    .map(|(_, source)| (*key, source.clone()))
            })
            .collect(),
        trailer,
        files: mode.files.clone(),
    }
}

/// Make the run directory, or say what it needs (section 13.9).
pub fn make_run_dir(dir: &Path) -> anyhow::Result<()> {
    let writable = std::fs::create_dir_all(dir).and_then(|()| {
        let probe = dir.join(format!(".muru-{}", std::process::id()));
        std::fs::write(&probe, b"")?;
        std::fs::remove_file(&probe)
    });

    writable.map_err(|error| {
        // SAFETY: getuid has no preconditions and cannot fail.

        let uid = unsafe { libc::getuid() };
        anyhow::anyhow!(run_dir_error(dir, &error, uid))
    })?;
    group_writable(dir, 0o770);
    Ok(())
}

/// What the run directory needs, from why it could not be written: a
/// volume on a read-only root filesystem, or, for a user who may not
/// create it, the image line that makes it for them.
fn run_dir_error(dir: &Path, error: &std::io::Error, uid: u32) -> String {
    let dir = dir.display();

    match error.kind() {
        std::io::ErrorKind::ReadOnlyFilesystem => format!(
            "the run directory {dir} cannot be written ({error}); with a read-only root \
             filesystem give it a writable volume, a tmpfs or an emptyDir mounted at {dir}, or \
             name another with --run-dir"
        ),
        std::io::ErrorKind::PermissionDenied => format!(
            "the run directory {dir} cannot be written by user {uid} ({error}); make it in the \
             image for that user, with RUN install -d -o {uid} -g 0 -m 0770 {dir}, mount a \
             writable volume at {dir}, or name another with --run-dir"
        ),
        _ => format!(
            "the run directory {dir} cannot be written ({error}); mount a writable volume at \
             {dir}, or name another with --run-dir"
        ),
    }
}

/// Make a directory serve creates writable by its group, which a
/// platform that runs containers under an arbitrary user ID shares as
/// group 0.
pub fn group_writable(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt as _;

    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
}

/// The runtime library the interpreter's own environment holds, when it
/// is muructl's version, which needs nothing put on PYTHONPATH.
pub fn environment_library(python: &muru_provision::Resolved) -> Option<muru_provision::Provided> {
    let version = muru_provision::runtime::pep440(env!("CARGO_PKG_VERSION"));

    python
        .probe
        .muru
        .as_ref()
        .filter(|found| found.version == version)
        .map(|_| muru_provision::Provided {
            pythonpath: None,
            version,
            how: muru_provision::runtime::How::Environment,
            notes: Vec::new(),
        })
}

/// Section 13.9: the runtime library, from the environment when it
/// matches muructl's version, else from the image's runtime directory,
/// and never fetched.
pub fn runtime_library(
    python: &muru_provision::Resolved,
    runtime_dir: &Path,
) -> anyhow::Result<muru_provision::Provided> {
    if let Some(own) = environment_library(python) {
        return Ok(own);
    }

    let version = muru_provision::runtime::pep440(env!("CARGO_PKG_VERSION"));

    let package = runtime_dir.join("muru");
    let installed = std::fs::read_dir(runtime_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            name.strip_prefix("muru-")
                .and_then(|rest| rest.strip_suffix(".dist-info"))
                .map(str::to_owned)
        })
        .next();

    match installed {
        Some(found) if package.is_dir() && found == version => Ok(muru_provision::Provided {
            pythonpath: Some(runtime_dir.to_path_buf()),
            version,
            how: muru_provision::runtime::How::Directory,
            notes: Vec::new(),
        }),
        Some(found) if package.is_dir() => anyhow::bail!(
            "the runtime library in {} is {found} and muructl is {version}; build the image \
             with the same muructl that runs it",
            runtime_dir.display()
        ),
        _ => anyhow::bail!(
            "no runtime library for {} ({}): build the image with muructl build --runtime-dir \
             {}, or add muru {version} to the environment",
            python.python.display(),
            python.probe.tag(),
            runtime_dir.display()
        ),
    }
}

/// `muructl probe`: ask a `muructl serve` in this container, or the
/// daemon, one of the probes' questions (section 13.9).
#[derive(Args)]
pub struct ProbeArgs {
    /// live, ready or startup.
    #[arg(value_name = "PROBE")]
    probe: String,

    /// Narrow ready and startup to one application of the daemon.
    #[arg(long, value_name = "APP")]
    app: Option<String>,

    /// The workers each needed group of a daemon's serving releases must
    /// have ready for ready (default 1); under muructl serve its own
    /// --min-ready applies.
    #[arg(long, value_name = "N")]
    min_ready: Option<u32>,

    #[command(flatten)]
    socket: crate::admin::SocketArgs,
}

/// Run `muructl probe`, exiting 0 when the answer is yes and 1 otherwise,
/// with why on standard error. A `muructl serve` is found first, by the
/// probe socket in its run directory (`--run-dir`, else MURU_RUN_DIR,
/// else /run/muru); otherwise the daemon is asked over its admin socket,
/// found as the other commands find it.
pub fn probe(args: ProbeArgs) -> anyhow::Result<()> {
    let path = match args.probe.as_str() {
        "live" => "/livez",
        "ready" => "/readyz",
        "startup" => "/startupz",
        other => anyhow::bail!("{other:?} is not a probe: live, ready or startup"),
    };

    let run_dir = args
        .socket
        .run_dir()
        .map(Path::to_path_buf)
        .or_else(|| std::env::var_os("MURU_RUN_DIR").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from(DEFAULT_RUN_DIR));
    let socket = run_dir.join(PROBE_SOCKET);

    let (ok, text) = if socket.exists() {
        probe_serve(&socket, path)
    } else {
        probe_daemon(&args)
    };

    if ok {
        println!("{text}");
        std::process::exit(0);
    }

    eprintln!("muru: {text}");
    std::process::exit(1);
}

/// Ask a serve over its probe socket.
fn probe_serve(socket: &Path, path: &str) -> (bool, String) {
    let answer = (|| -> std::io::Result<String> {
        let mut stream = std::os::unix::net::UnixStream::connect(socket)?;
        stream.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
        write!(stream, "GET {path} HTTP/1.0\r\nHost: probe\r\n\r\n")?;
        let mut text = String::new();
        stream.read_to_string(&mut text)?;
        Ok(text)
    })();

    let text = match answer {
        Ok(text) => text,
        Err(error) => {
            return (
                false,
                format!("no muructl serve answers at {} ({error})", socket.display()),
            );
        }
    };

    let ok = text.starts_with("HTTP/1.1 200") || text.starts_with("HTTP/1.0 200");
    let body = text
        .split_once("\r\n\r\n")
        .map_or("", |(_, body)| body)
        .trim();
    (ok, body.to_owned())
}

/// Ask the daemon over its admin socket.
fn probe_daemon(args: &ProbeArgs) -> (bool, String) {
    let asked = async {
        let mut client = muru_controller::client::connect(&args.socket.endpoint()?).await?;
        let answer = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            client.probe(muru_proto::admin::v1::ProbeRequest {
                probe: args.probe.clone(),
                app: args.app.clone().unwrap_or_default(),
                min_ready: args.min_ready.unwrap_or(1),
            }),
        )
        .await
        .map_err(|_| anyhow::anyhow!("the daemon did not answer within 5 s"))?
        .map_err(|status| anyhow::anyhow!("{}", status.message()))?
        .into_inner();
        anyhow::Ok(answer)
    };

    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => return (false, error.to_string()),
    };

    match runtime.block_on(asked) {
        Ok(answer) if answer.ok => (true, "ok".to_owned()),
        Ok(answer) => (false, answer.reason),
        Err(error) => (false, format!("{error:#}")),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn an_item_of_a_list_merged_by_name_keeps_the_layer_that_gave_it() {
        // Issue 1262: the serve file gives two request timeouts, the
        // variable one of them again and the command line a third.

        let timeouts = |items: &[&str]| -> BTreeMap<&'static str, Value> {
            let items = items.iter().map(|item| (*item).to_owned()).collect();
            [("timeout", Value::List(items))].into()
        };

        let file = "[serve.limits] in /etc/muru/serve.toml";
        let mut layered = Layered::default();
        layered
            .lay(timeouts(&["deadline=5m", "queue=20s"]), file, true)
            .expect("the file's");
        layered
            .lay(timeouts(&["queue=10s"]), "MURU_SERVE_TIMEOUT", false)
            .expect("the variable's");

        // An item a later layer leaves alone keeps its layer, and one
        // it gives again is that layer's.

        assert_eq!(layered.item_source("timeout", "deadline"), Some(file));
        assert_eq!(
            layered.item_source("timeout", "queue"),
            Some("MURU_SERVE_TIMEOUT")
        );
        assert_eq!(layered.item_source("timeout", "body_idle"), None);
        assert_eq!(
            layered.values["timeout"].1,
            format!("{file}, MURU_SERVE_TIMEOUT")
        );

        // The caps' sources follow, in the caps' order. An option's is
        // left to the run, which names the option.

        layered
            .lay(
                timeouts(&["body_idle=1m"]),
                crate::print_config::COMMAND_LINE,
                false,
            )
            .expect("the option's");
        layered
            .lay(
                [("max_body_size", Value::Text("20MB".to_owned()))].into(),
                "MURU_SERVE_MAX_BODY_SIZE",
                false,
            )
            .expect("the size");

        assert_eq!(
            layered.cap_sources(),
            [
                Some("MURU_SERVE_MAX_BODY_SIZE".to_owned()),
                Some("MURU_SERVE_TIMEOUT".to_owned()),
                Some(file.to_owned()),
                None,
                None,
                None,
            ]
        );
    }

    #[test]
    fn the_commit_is_the_options_else_the_variables() {
        let variable =
            |name: &str| (name == "MURU_SERVE_METADATA_COMMIT").then(|| "abc".to_owned());
        let none = |_: &str| None;
        let flag = |commit: &str| vec![("commit".to_owned(), commit.to_owned())];

        assert_eq!(revision(&[], &none).unwrap(), None);
        assert_eq!(revision(&[], &variable).unwrap(), Some("abc".to_owned()));
        assert_eq!(
            revision(&flag("4f2a9c1"), &variable).unwrap(),
            Some("4f2a9c1".to_owned())
        );

        // An empty commit is none, and commit is the one key.

        assert_eq!(revision(&flag(""), &variable).unwrap(), None);
        let refused = revision(&[("ref".to_owned(), "main".to_owned())], &none).unwrap_err();
        assert_eq!(
            refused.to_string(),
            "--metadata ref: muructl serve takes commit=COMMIT alone"
        );
    }

    fn parse(argv: &[&str]) -> ServeArgs {
        #[derive(Parser)]
        struct Cli {
            #[command(flatten)]
            args: ServeArgs,
        }

        Cli::try_parse_from(std::iter::once("serve").chain(argv.iter().copied()))
            .expect("parses")
            .args
    }

    #[test]
    fn a_command_finds_its_settings_where_serve_does() {
        let dir = tempfile::tempdir().expect("a directory");
        std::fs::write(
            dir.path().join("muru.toml"),
            "entrypoint = 'app:application'\n[serve]\n\
             data_dir = '/table/data'\nclean_env = true\n\
             pass_env = ['TZ']\n",
        )
        .expect("the project file");
        let project = dir.path().display().to_string();
        let environment = |name: &str| match name {
            "MURU_SERVE_CHDIR" => Some(project.clone()),
            "MURU_SERVE_PYTHON" => Some("/env/python".to_owned()),
            "MURU_SERVE_STATIC_DIR" => Some("/env/static".to_owned()),
            "MURU_SERVE_RUNTIME_DIR" => Some("/env/runtime".to_owned()),
            "MURU_SERVE_PASS_ENV" => Some("TZ,LANG".to_owned()),
            "VIRTUAL_ENV" => Some("/venv".to_owned()),
            _ => None,
        };

        // The interpreter and the runtime directory are no keys of a
        // file: the environment gives them, and a flag over it.

        let settings = command_settings(None, None, None, environment).expect("settings");
        assert_eq!(settings.project, dir.path());
        assert_eq!(settings.python.as_deref(), Some("/env/python"));
        assert_eq!(
            settings.runtime_dir.as_deref(),
            Some(Path::new("/env/runtime"))
        );

        // Issue 1105: serve's places and clean environment, from its
        // table and its variables, for a command that takes its way. A
        // variable gives the whole of pass_env.

        let table = muru_config::load_project(dir.path()).expect("valid");
        let way = serve_way(dir.path(), table.as_ref(), None, environment).expect("serve's way");

        assert_eq!(
            way,
            ServeWay {
                places: crate::places::ServeDirs {
                    data: Some("/table/data".to_owned()),
                    static_dir: Some("/env/static".to_owned()),
                    ..Default::default()
                },
                clean_env: true,
                pass_env: vec!["TZ".to_owned(), "LANG".to_owned()],
                files: Vec::new(),
            }
        );

        // Issue 1158: the serve file over the project's table, its
        // pass_env added to the table's, and its places and vars kept
        // with its path for the bindings.

        let mounted = dir.path().join("serve.toml");
        std::fs::write(
            &mounted,
            "[serve]\ndata_dir = '/file/data'\npass_env = ['AWS_*']\n\
             [places]\nreports = '/srv/reports'\n",
        )
        .expect("the serve file");
        let none = |_: &str| None;
        let way = serve_way(dir.path(), table.as_ref(), Some(&mounted), none).expect("its way");
        assert_eq!(way.places.data.as_deref(), Some("/file/data"));
        assert_eq!(way.pass_env, ["TZ".to_owned(), "AWS_*".to_owned()]);
        assert!(way.clean_env);
        let (path, tables) = way.files.first().expect("the file's tables");
        assert_eq!(*path, mounted);
        assert!(tables.places.contains_key("reports"));

        let flagged = command_settings(
            Some(dir.path()),
            Some("/flag/python"),
            Some(Path::new("/flag/runtime")),
            environment,
        )
        .expect("settings");
        assert_eq!(flagged.python.as_deref(), Some("/flag/python"));
        assert_eq!(
            flagged.runtime_dir.as_deref(),
            Some(Path::new("/flag/runtime"))
        );

        // Nothing set leaves both to be found as a run finds them.

        let bare = tempfile::tempdir().expect("a directory");
        let unset = command_settings(Some(bare.path()), None, None, |name: &str| {
            (name == "VIRTUAL_ENV").then(|| "/venv".to_owned())
        })
        .expect("settings");
        assert_eq!(unset.python, None);
        assert_eq!(unset.runtime_dir, None);
    }

    #[test]
    fn the_projects_serve_file_lies_between_its_table_and_the_named_file() {
        // Issue 1199: muru.serve.toml beside the project is read with
        // nothing naming it, over the serve table and under the file
        // --config names, and may name the image's absolute paths.

        let dir = tempfile::tempdir().expect("a directory");
        std::fs::write(
            dir.path().join("muru.toml"),
            "entrypoint = 'app:application'\n\
             [places]\ndatasets = {}\nreports = {}\n\
             [serve]\nthreads = 2\nmin_ready = 2\npass_env = ['TZ']\n",
        )
        .expect("the project file");

        let committed = dir.path().join(PROJECT_SERVE_FILE);
        std::fs::write(
            &committed,
            "tracing = true\nlazy_imports = true\n\
             [serve]\nthreads = 4\nprocesses = 3\ndata_dir = '/data'\npass_env = ['AWS_*']\n\
             [places]\ndatasets = '/datasets'\nreports = '/reports'\n",
        )
        .expect("the project's serve file");

        let project = dir.path().display().to_string();
        let image = std::path::absolute(&committed).expect("absolute");
        let in_image = format!("[serve] in {}", image.display());
        let none = |_: &str| None;
        let (_, mode, layered) = prepare(&parse(&[&project]), None, none).expect("prepares");
        assert_eq!(
            layered.values["threads"],
            (Value::Text("4".into()), in_image.clone())
        );
        assert_eq!(layered.text("data_dir"), Some("/data"));
        assert_eq!(layered.text("min_ready"), Some("2"));
        assert_eq!(
            layered.list("pass_env"),
            ["TZ".to_owned(), "AWS_*".to_owned()]
        );
        assert_eq!(mode.files, std::slice::from_ref(&image));
        assert_eq!(mode.given.places["datasets"].value, "/datasets");

        // The named file is over it, key by key, and each of the
        // settings the application loads with is named by its file.

        let mounted = dir.path().join("mounted.toml");
        std::fs::write(
            &mounted,
            "lazy_imports = false\n[serve]\nthreads = 6\n[places]\nreports = '/srv/reports'\n",
        )
        .expect("the named file");
        let file = mounted.display().to_string();
        let (_, mode, layered) =
            prepare(&parse(&[&project, "--config", &file]), None, none).expect("prepares");
        assert_eq!(layered.text("threads"), Some("6"));
        assert_eq!(layered.values["processes"].1, in_image);
        assert_eq!(mode.files, [image.clone(), mounted.clone()]);
        assert_eq!(mode.given.places["datasets"].value, "/datasets");
        assert_eq!(mode.given.places["reports"].value, "/srv/reports");
        let overlay = mode.overlay.expect("the files' overlay");
        assert_eq!(overlay.path, mounted);
        assert_eq!(overlay.tracing_from, Some(image.clone()));
        assert_eq!(overlay.lazy_imports, Some(false));
        assert_eq!(overlay.lazy_imports_from, Some(mounted));

        // A command that takes serve's way reads it too.

        let table = muru_config::load_project(dir.path()).expect("the project");
        let way = serve_way(dir.path(), table.as_ref(), None, none).expect("its way");
        assert_eq!(way.places.data.as_deref(), Some("/data"));
        assert_eq!(way.files.len(), 1);

        // serve never reads muru.local.toml, and says so when the
        // project has one; outside a container it says what it is for.

        assert!(start_warnings(dir.path(), true).is_empty());
        std::fs::write(dir.path().join("muru.local.toml"), "[run]\nthreads = 9\n")
            .expect("the local file");
        let warnings = start_warnings(dir.path(), false);
        assert_eq!(warnings.len(), 2);
        assert!(warnings[0].contains("muru.local.toml is not read by muructl serve"));
        assert!(warnings[1].contains("is not running in a container"));
        let (_, _, layered) = prepare(&parse(&[&project]), None, none).expect("prepares");
        assert_eq!(layered.text("threads"), Some("4"));
    }

    #[test]
    fn the_serve_file_is_laid_over_the_projects_settings() {
        // Issue 1158: the project's file, the serve file, the variables,
        // then the options, with the file named as the source of each
        // value it sets.

        let dir = tempfile::tempdir().expect("a directory");
        std::fs::write(
            dir.path().join("muru.toml"),
            "entrypoint = 'app:application'\n\
             [[static]]\npath = '/assets/'\ndir = 'assets'\n\
             [serve]\nthreads = 2\nmin_ready = 2\n\
             timeout = ['hard=30s', 'start=20s']\nmemory = ['hard_limit=1GB']\n\
             pass_env = ['TZ']\naccess_log_exclude = ['path:/healthz']\n\
             trusted_proxy = ['10.0.0.1']\nservices = ['worker']\n\
             [[serve.static]]\npath = '/docs/'\ndir = 'docs'\ncache = { max_age = '1h' }\n",
        )
        .expect("the project file");

        let mounted = dir.path().join("mounted.toml");
        std::fs::write(
            &mounted,
            "tracing = true\n\
             [serve]\nthreads = 6\ntimeout = ['hard=60s']\nmemory = ['soft_limit=512MB']\n\
             pass_env = ['AWS_*']\naccess_log_exclude = ['path:/metrics']\n\
             trusted_proxy = ['10.0.0.2']\nservices = ['none']\n\
             [[static]]\npath = '/docs'\ndir = '/srv/docs'\nfallback = 'index.html'\n\
             [[static]]\npath = '/extra/'\ndir = 'extra'\n",
        )
        .expect("the serve file");

        let project = dir.path().display().to_string();
        let file = mounted.display().to_string();
        let args = parse(&[&project, "--config", &file]);
        let none = |_: &str| None;
        let (run, mode, layered) = prepare(&args, None, none).expect("prepares");
        let in_file = format!("[serve] in {file}");

        // A key the file sets is the file's, and one it leaves out the
        // project's.

        assert_eq!(
            layered.values["threads"],
            (Value::Text("6".into()), in_file.clone())
        );
        assert!(layered.values["min_ready"].1.starts_with("[serve] in "));
        assert!(layered.values["min_ready"].1.ends_with("muru.toml"));

        // Timeouts and memory settings merge by name, lists of names
        // add, and the proxies and the services are replaced.

        assert_eq!(
            layered.list("timeout"),
            ["start=20s".to_owned(), "hard=60s".to_owned()]
        );
        assert!(
            layered.values["timeout"]
                .1
                .ends_with(&format!(", {in_file}"))
        );
        assert_eq!(
            layered.list("memory"),
            ["hard_limit=1GB".to_owned(), "soft_limit=512MB".to_owned()]
        );
        assert_eq!(
            layered.list("pass_env"),
            ["TZ".to_owned(), "AWS_*".to_owned()]
        );
        assert_eq!(
            layered.list("access_log_exclude"),
            ["path:/healthz".to_owned(), "path:/metrics".to_owned()]
        );

        // The project's entry comes first, and is the one that may name
        // the project's request filters alone. A variable gives the list
        // whole, and none of it is the project's.

        assert_eq!(run.project_lists.exclude, 1);
        assert!(!run.project_lists.include);
        let given =
            |name: &str| (name == "MURU_SERVE_ACCESS_LOG_EXCLUDE").then(|| "errors".to_owned());
        let (run, ..) = prepare(&args, None, given).expect("prepares");
        assert_eq!(run.project_lists, crate::ProjectLists::default());

        assert_eq!(layered.list("trusted_proxy"), ["10.0.0.2".to_owned()]);
        assert_eq!(layered.values["trusted_proxy"].1, in_file);
        assert_eq!(layered.list("services"), ["none".to_owned()]);

        // Static entries go by prefix: the file's full entry takes the
        // place of the serve table's, whole, and may be absolute.

        let paths: Vec<&str> = mode
            .statics
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect();
        assert_eq!(paths, ["/docs", "/extra/"]);
        assert_eq!(mode.statics.entries[0].dir, "/srv/docs");
        assert_eq!(mode.statics.entries[0].cache, None);
        assert!(mode.statics.machine("/docs"));
        assert_eq!(
            mode.statics.source("/docs"),
            format!("[[static]] in {file}")
        );

        // What takes the place of the project's where the application
        // loads is kept with the file's path.

        let overlay = mode.overlay.expect("the file's overlay");
        assert_eq!(overlay.path, mounted);
        assert_eq!(overlay.tracing, Some(muru_config::Tracing::Enabled(true)));

        // A variable is over the file, and an option over the variable:
        // each merges a timeout by name and a static entry by prefix,
        // and gives the whole of a list of names.

        let environment = |name: &str| match name {
            "MURU_SERVE_CONFIG" => Some(file.clone()),
            "MURU_SERVE_THREADS" => Some("9".to_owned()),
            "MURU_SERVE_TIMEOUT" => Some("start=5s".to_owned()),
            "MURU_SERVE_PASS_ENV" => Some("LANG".to_owned()),
            "MURU_SERVE_STATIC" => Some("/extra/=/srv/extra".to_owned()),
            _ => None,
        };
        let args = parse(&[&project, "--timeout", "queue=2s", "--static", "/docs/=docs"]);
        let (_, mode, layered) = prepare(&args, None, environment).expect("prepares");

        assert_eq!(layered.values["threads"].1, "MURU_SERVE_THREADS");
        assert_eq!(
            layered.list("timeout"),
            [
                "hard=60s".to_owned(),
                "start=5s".to_owned(),
                "queue=2s".to_owned()
            ]
        );
        assert_eq!(layered.list("pass_env"), ["LANG".to_owned()]);
        assert_eq!(mode.statics.source("/extra/"), "MURU_SERVE_STATIC");
        assert_eq!(mode.statics.source("/docs/"), "command line");
        assert_eq!(mode.statics.entries.len(), 2);
        assert_eq!(mode.statics.entries[1].fallback, None);

        // A file that is not there, or holds what is not its own, stops
        // the start.

        let missing = parse(&[&project, "--config", "/nowhere/serve.toml"]);
        assert!(prepare(&missing, None, none).is_err());

        std::fs::write(&mounted, "entrypoint = 'other:app'\n").expect("the serve file");
        let refused = prepare(&parse(&[&project, "--config", &file]), None, none)
            .err()
            .expect("refused");
        assert!(
            format!("{refused:#}").contains("entrypoint is not a key of"),
            "{refused:#}"
        );
    }

    #[test]
    fn relative_run_and_runtime_directories_are_made_absolute_where_they_are_read() {
        // Issue 1162: from the directory the command runs in, whichever
        // of the flag and the variable gave the value.

        let here = std::env::current_dir().expect("a working directory");
        let args = parse(&["app:application", "--run-dir", "run"]);
        let environment =
            |name: &str| (name == "MURU_SERVE_RUNTIME_DIR").then(|| "opt/rt".to_owned());
        let (_, mode, layered) = prepare(&args, None, environment).expect("valid");
        assert_eq!(mode.run_dir, here.join("run"));
        assert_eq!(mode.runtime_dir, here.join("opt/rt"));
        assert_eq!(
            layered.text("run_dir"),
            Some(here.join("run").to_str().expect("text"))
        );

        // Issue 1167: an empty MURU_RUN_DIR means the default, as it does
        // for the daemon's locations.

        let empty = |name: &str| (name == "MURU_RUN_DIR").then(String::new);
        let (_, mode, _) = prepare(&parse(&["app:application"]), None, empty).expect("valid");
        assert_eq!(mode.run_dir, Path::new(DEFAULT_RUN_DIR));

        let dir = tempfile::tempdir().expect("a directory");
        let variable = |name: &str| (name == "MURU_SERVE_RUNTIME_DIR").then(|| "env/rt".to_owned());
        let named = command_settings(Some(dir.path()), None, None, variable).expect("settings");
        assert_eq!(named.runtime_dir, Some(here.join("env/rt")));

        let none = |_: &str| None;
        let flagged = command_settings(Some(dir.path()), None, Some(Path::new("rt")), none)
            .expect("settings");
        assert_eq!(flagged.runtime_dir, Some(here.join("rt")));
    }

    #[test]
    fn flags_win_over_the_environment_and_the_environment_over_defaults() {
        let args = parse(&["app:application", "--threads", "8"]);
        let environment = |name: &str| match name {
            "MURU_SERVE_THREADS" => Some("2".to_owned()),
            "MURU_SERVE_LISTEN" => Some("0.0.0.0:9000".to_owned()),
            "MURU_SERVE_ACCESS_LOG_EXCLUDE" => Some("path:/healthz, path:/static".to_owned()),
            "MURU_SERVE_TIMESTAMPS" => Some("true".to_owned()),
            _ => None,
        };
        let (run, mode, layered) = prepare(&args, None, environment).expect("prepares");

        assert_eq!(
            layered.values["threads"],
            (Value::Text("8".into()), "command line".into())
        );
        assert_eq!(layered.values["listen"].1, "MURU_SERVE_LISTEN");
        assert_eq!(
            layered.list("access_log_exclude"),
            ["path:/healthz".to_owned(), "path:/static".to_owned()]
        );
        assert!(layered.flag("timestamps"));
        assert_eq!(run.threads, Some(8));
        assert!(run.public);
        assert_eq!(
            mode.admin_listen,
            Some("0.0.0.0:9090".parse().expect("address"))
        );
        assert_eq!(mode.run_dir, PathBuf::from(DEFAULT_RUN_DIR));
    }

    #[test]
    fn a_list_of_what_to_log_with_nothing_in_it_is_refused_but_not_from_a_variable() {
        let logged = |flags: &[&str], variable: &'static str, value: &'static str| {
            let mut arguments = vec!["app:application"];
            arguments.extend(flags);
            let read = |name: &str| (name == variable).then(|| value.to_owned());

            prepare(&parse(&arguments), None, read)
                .map(|(run, ..)| (run.access_log, run.access_log_exclude))
                .map_err(|error| error.to_string())
        };
        let list = |texts: &[&str]| {
            texts
                .iter()
                .map(|&text| text.to_owned())
                .collect::<Vec<_>>()
        };

        let include = "MURU_SERVE_ACCESS_LOG";
        let exclude = "MURU_SERVE_ACCESS_LOG_EXCLUDE";
        assert_eq!(logged(&[], include, ""), Ok((None, Vec::new())));
        assert_eq!(
            logged(&[], include, "errors, slow:2s"),
            Ok((Some(list(&["errors", "slow:2s"])), Vec::new()))
        );
        assert_eq!(
            logged(&["--access-log-exclude", ""], exclude, "path:/healthz"),
            Ok((None, Vec::new())),
            "the option's list, with nothing in it, takes the place of the variable's"
        );
        assert_eq!(logged(&[], exclude, ""), Ok((None, Vec::new())));

        let refused = logged(&["--access-log", ""], "", "").expect_err("refused");
        assert!(
            refused.starts_with("command line: access_log has nothing in it"),
            "{refused}"
        );
        let refused = logged(&[], include, "off:1").expect_err("refused");
        assert!(
            refused.starts_with("MURU_SERVE_ACCESS_LOG: access_log: "),
            "{refused}"
        );
    }

    #[test]
    fn bad_values_are_refused_naming_the_flag() {
        let args = parse(&["app:application", "--log-format", "xml"]);
        let Err(error) = prepare(&args, None, |_| None) else {
            panic!("--log-format xml was accepted");
        };
        assert!(error.to_string().contains("--log-format"), "{error}");

        let args = parse(&["app:application"]);
        let Err(error) = prepare(&args, None, |name| {
            (name == "MURU_SERVE_ADMIN_STATUS").then(|| "maybe".to_owned())
        }) else {
            panic!("MURU_SERVE_ADMIN_STATUS=maybe was accepted");
        };
        assert!(
            format!("{error:#}").contains("MURU_SERVE_ADMIN_STATUS"),
            "{error:#}"
        );
    }

    #[test]
    fn trusted_proxies_are_checked() {
        let args = parse(&["app:application", "--trusted-proxy", "private"]);
        assert!(prepare(&args, None, |_| None).is_ok());

        let args = parse(&["app:application", "--trusted-proxy", "not-an-address"]);
        let Err(error) = prepare(&args, None, |_| None) else {
            panic!("a bad --trusted-proxy was accepted");
        };
        assert!(error.to_string().contains("--trusted-proxy"), "{error}");
    }

    #[test]
    fn a_unix_socket_is_listened_on_by_its_absolute_path() {
        // Section 13.9: the socket is in a volume a sidecar mounts too,
        // with the directory's group unless one is given.

        let args = parse(&[
            "app:application",
            "--listen",
            "unix:/shared/http.sock",
            "--trusted-proxy",
            "unix",
        ]);
        let (_, mode, _) = prepare(&args, None, |_| None).expect("prepares");
        let socket = mode.listen_socket.expect("a socket");
        assert_eq!(socket.path, PathBuf::from("/shared/http.sock"));
        assert_eq!(socket.mode, 0o660);
        assert_eq!((socket.owner, socket.group), (None, None));
        assert!(socket.group_of_directory);

        let args = parse(&[
            "app:application",
            "--listen",
            "unix:/shared/http.sock",
            "--listen-mode",
            "0666",
            "--listen-group",
            "101",
        ]);
        let (_, mode, _) = prepare(&args, None, |_| None).expect("prepares");
        let socket = mode.listen_socket.expect("a socket");
        assert_eq!((socket.mode, socket.group.as_deref()), (0o666, Some("101")));

        // A TCP address has no socket, and the socket's keys are not its.

        let args = parse(&["app:application"]);
        let (_, mode, _) = prepare(&args, None, |_| None).expect("prepares");
        assert!(mode.listen_socket.is_none());

        for (argv, said) in [
            (
                &["--listen", "unix:http.sock"][..],
                "give the socket's absolute path",
            ),
            (&["--listen", "unix:run/http.sock"][..], "relative path"),
            (
                &["--listen-mode", "0660"][..],
                "--listen-mode is for a Unix socket",
            ),
            (
                &["--listen-group", "www"][..],
                "--listen-group is for a Unix socket",
            ),
            (
                &["--listen", "unix:/shared/http.sock", "--listen-mode", "rw"][..],
                "--listen-mode",
            ),
        ] {
            let argv: Vec<&str> = std::iter::once("app:application")
                .chain(argv.iter().copied())
                .collect();
            let Err(error) = prepare(&parse(&argv), None, |_| None) else {
                panic!("{argv:?} was accepted");
            };
            assert!(format!("{error:#}").contains(said), "{error:#}");
        }
    }

    #[test]
    fn the_shutdown_delay_fits_inside_its_budget() {
        let args = parse(&["app:application"]);
        let (_, mode, _) = prepare(&args, None, |_| None).expect("prepares");
        assert_eq!(mode.shutdown.delay, Duration::ZERO);
        assert_eq!(mode.shutdown.budget, Duration::from_secs(8));

        let args = parse(&["app:application", "--shutdown-delay", "5s"]);
        let (_, mode, _) = prepare(&args, None, |name| {
            (name == "MURU_SERVE_SHUTDOWN_BUDGET").then(|| "25s".to_owned())
        })
        .expect("prepares");
        assert_eq!(mode.shutdown.delay, Duration::from_secs(5));
        assert_eq!(mode.shutdown.budget, Duration::from_secs(25));

        let args = parse(&["app:application", "--shutdown-delay", "10s"]);
        let Err(error) = prepare(&args, None, |_| None) else {
            panic!("a delay longer than the budget was accepted");
        };
        assert!(error.to_string().contains("shutdown_delay"), "{error}");
    }

    #[test]
    fn the_container_limits_are_reported_and_size_nothing() {
        let limits = Limits {
            dir: PathBuf::from("/sys/fs/cgroup"),
            cpu_max: Some((150_000, 100_000)),
            cpus: Some(64),
            memory_max: Some(4 << 30),
            cpu_stat: Default::default(),
        };
        let args = parse(&["app:application"]);
        let (run, mode, _) = prepare(&args, Some(&limits), |_| None).expect("prepares");
        assert_eq!(run.processes, None);
        assert_eq!(mode.cgroup(), Some(PathBuf::from("/sys/fs/cgroup")));

        // The first line gives the limits; a line about the spool follows
        // where the run directory is in memory, as /run is on many Linux
        // machines, which a test of its own covers.

        assert_eq!(
            mode.start_lines.first().map(String::as_str),
            Some(
                "container limits: 1.5 CPUs from cpu.max 150000 100000, memory.max 4.0GB with 410MB of headroom"
            )
        );

        // There is no count worked out from the CPUs to ask for.

        let args = parse(&["app:application", "--processes", "auto"]);
        let Err(error) = prepare(&args, Some(&limits), |_| None) else {
            panic!("--processes auto was accepted");
        };
        assert!(
            error.to_string().contains("is not a number of workers"),
            "{error}"
        );
    }

    #[test]
    fn a_spool_in_memory_takes_the_headroom_as_its_quota() {
        let limits = Limits {
            dir: PathBuf::from("/sys/fs/cgroup"),
            cpu_max: None,
            cpus: None,
            memory_max: Some(1 << 30),
            cpu_stat: Default::default(),
        };
        let args = parse(&["app:application"]);
        let (_, mode, _) = prepare(&args, Some(&limits), |_| None).expect("prepares");
        let mut mode = mode.spool;
        mode.spool_in_memory = true;
        mode.spool_quota = DEFAULT_SPOOL_QUOTA;

        let (quota, note) = mode.spool_quota_under(Some(&limits));
        assert_eq!(quota, 128 << 20);
        assert!(note.is_some_and(|note| note.ends_with("their quota is the headroom, 128MB")));

        // One that is set is kept, with a warning when it is more than
        // the headroom.

        mode.spool_quota_set = true;
        let (quota, note) = mode.spool_quota_under(Some(&limits));
        assert_eq!(quota, DEFAULT_SPOOL_QUOTA);
        assert!(note.is_some_and(|note| note.starts_with("warning: ")));

        mode.spool_quota = 64 << 20;
        assert_eq!(mode.spool_quota_under(Some(&limits)), (64 << 20, None));

        // Without a memory limit nothing changes.

        mode.spool_quota_set = false;
        mode.spool_quota = DEFAULT_SPOOL_QUOTA;
        assert_eq!(mode.spool_quota_under(None), (DEFAULT_SPOOL_QUOTA, None));
    }

    #[test]
    fn the_build_records_runtime_directory_is_beneath_every_setting() {
        // Issue 1105: the runtime directory of the project's environment's
        // build record, said as such, and a setting over it.

        let dir = tempfile::tempdir().expect("a directory");
        let environment = dir.path().join(".venv");
        std::fs::create_dir(&environment).expect("the environment");
        muru_provision::Record::new(
            muru_provision::record::Kind::Deployment,
            "1.0.0",
            dir.path(),
            Some(Path::new("/opt/recorded")),
        )
        .write(&environment)
        .expect("the record");

        let chdir = dir.path().display().to_string();
        let args = parse(&["app:application", "--chdir", &chdir]);
        let (_, mode, layered) = prepare(&args, None, |_| None).expect("prepares");
        let from = format!(
            "the build record {}",
            environment.join("muru.build.toml").display()
        );

        assert_eq!(mode.runtime_dir, Path::new("/opt/recorded"));
        assert_eq!(mode.runtime_dir_from.as_deref(), Some(from.as_str()));
        assert_eq!(layered.values["runtime_dir"].1, from);

        // Issue 1169: neither directory is a row of the serve table
        // --print-config prints; each is a line after it.

        let shown = report(&layered, &mode);
        assert_eq!(
            shown.trailer[..2],
            [
                format!("The run directory is {DEFAULT_RUN_DIR} (default)."),
                format!("The runtime directory is /opt/recorded ({from})."),
            ]
        );

        let (_, mode, _) = prepare(&args, None, |name| {
            (name == "MURU_SERVE_RUNTIME_DIR").then(|| "/opt/set".to_owned())
        })
        .expect("prepares");
        assert_eq!(mode.runtime_dir, Path::new("/opt/set"));
        assert_eq!(
            mode.runtime_dir_from.as_deref(),
            Some("MURU_SERVE_RUNTIME_DIR")
        );

        let flagged = parse(&[
            "app:application",
            "--chdir",
            &chdir,
            "--runtime-dir",
            "/opt/flag",
        ]);
        let (_, mode, _) = prepare(&flagged, None, |_| None).expect("prepares");
        assert_eq!(mode.runtime_dir_from.as_deref(), Some("--runtime-dir"));

        // With no record, the default, named by nothing.

        std::fs::remove_file(environment.join("muru.build.toml")).expect("removed");
        let (_, mode, _) = prepare(&args, None, |_| None).expect("prepares");
        assert_eq!(mode.runtime_dir, Path::new(DEFAULT_RUNTIME_DIR));
        assert_eq!(mode.runtime_dir_from, None);
    }

    #[test]
    fn the_admin_port_can_be_closed() {
        let args = parse(&["app:application", "--admin-listen", "off"]);
        let (_, mode, _) = prepare(&args, None, |_| None).expect("prepares");
        assert_eq!(mode.admin_listen, None);
    }

    #[test]
    fn the_run_directory_error_says_what_fixes_it() {
        let dir = Path::new("/run/muru");

        // A user who may not create it is given the image line, with
        // its own user ID.

        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let message = run_dir_error(dir, &denied, 10001);
        assert!(message.starts_with("the run directory /run/muru cannot be written by user 10001"));
        assert!(message.contains("RUN install -d -o 10001 -g 0 -m 0770 /run/muru"));

        // A read-only root filesystem needs a volume instead.

        let read_only = std::io::Error::from(std::io::ErrorKind::ReadOnlyFilesystem);
        let message = run_dir_error(dir, &read_only, 10001);
        assert!(message.contains("with a read-only root filesystem give it a writable volume"));
        assert!(!message.contains("install -d"));
    }
}
