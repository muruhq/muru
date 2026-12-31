//! What the daemon takes from its configuration file (design specification
//! section 10.3 and appendix C), built the same way when the daemon
//! starts and when `muructl daemon reload` or SIGHUP reads the file
//! again (section 13.3), so the two never read it differently. The daemon
//! diffs a fresh `NodeSettings` against what it runs with and applies the
//! difference.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use muru_common::filters::{PathOf, Reach};
use muru_config::listen::Address;
use muru_proto::edge::v1 as pb;

/// A tunnel listener's tunnel (section 13.18): what its agent is
/// started with, and where its requests arrive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunnelSetting {
    /// The listener's name.
    pub name: String,
    /// The socket the daemon makes for the agent's requests, `NAME.sock`
    /// in the directory `t` of the runtime directory.
    pub socket: PathBuf,
    /// The agent that makes the tunnel.
    pub provider: muru_config::TunnelProvider,
    /// The tunnel's token, as a store and a key in it.
    pub token: muru_config::SecretRef,
    /// The agent's program; `cloudflared` on `PATH` when none.
    pub command: Option<String>,
    /// Arguments passed to the agent after Muru's own.
    pub args: Vec<String>,
}

/// The mode of a tunnel listener's socket: its owner connects, the
/// service user the agent runs as, and no one else.
pub const TUNNEL_SOCKET_MODE: u32 = 0o600;

/// Settings a command line gives in place of the file's: `muructl daemon
/// run --listen`, `--metrics`, `--dashboard` and `--user`. They hold
/// across reloads, so a daemon started on `--listen` keeps that listener
/// whatever the file says.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Overrides {
    /// Serve plain HTTP on this address alone.
    pub listen: Option<SocketAddr>,
    /// Serve metrics here.
    pub metrics: Option<SocketAddr>,
    /// Serve the dashboard here.
    pub dashboard: Option<SocketAddr>,
    /// The service user.
    pub user: Option<String>,
}

/// The daemon's settings from its file, checked, with the overrides laid
/// over them.
#[derive(Debug, Clone)]
pub struct NodeSettings {
    /// The listeners, each with whether it carries TLS; the first is the
    /// main one. A Unix socket listener is its resolved path (section
    /// 4.2), a bare name being a socket in the runtime directory.
    pub listeners: Vec<(Address, bool)>,
    /// The files of the Unix socket listeners among them, each with the
    /// owner, group and mode its file is given.
    pub listener_sockets: Vec<crate::listen::SocketFile>,
    /// Section 13.18: the tunnels of the listeners that are tunnels',
    /// each with the socket the daemon makes for it.
    pub tunnels: Vec<TunnelSetting>,
    /// The `[limits]` table with the defaults for the rest (section 4.6).
    pub limits: muru_edge::Limits,
    /// Which of the caps on what an application may ask for a request
    /// the `[limits]` table states, in the order of `caps::KEYS`; the
    /// others are built-in (issue 1255).
    pub caps_stated: [bool; crate::caps::COUNT],
    /// Section 6.13: the listeners that limit cleartext HTTP/2 to some
    /// clients, with those clients.
    pub h2c: Vec<pb::H2cPolicy>,
    /// Section 4.18: the listeners with limits of their own, with those
    /// limits.
    pub listener_limits: Vec<pb::ListenerLimits>,
    /// Section 4.7: the listeners with proxy settings of their own, with
    /// those settings.
    pub listener_proxies: Vec<pb::ListenerProxy>,
    /// Section 4.3: the TLS listeners with a certificate of their own,
    /// with that certificate as the file names it.
    pub listener_certificates: Vec<(SocketAddr, muru_config::Certificate)>,
    /// Where the Prometheus exposition is served, or nowhere.
    pub metrics: Option<SocketAddr>,
    /// Where the dashboard and JSON gateway are served, or nowhere.
    pub dashboard: Option<SocketAddr>,
    /// The webhooks events are delivered to (section 11.5).
    pub sinks: Vec<crate::sinks::Webhook>,
    /// How long events are kept (`[events]` keep and max_count, section
    /// 11.5).
    pub events: crate::store::EventRetention,
    /// The overlays' signed webhook (section 9.10), or none.
    pub overlay_webhook: Option<crate::triggers::Webhook>,
    /// The secret stores (section 10.8).
    pub secrets: Vec<crate::secrets::Store>,
    /// `[secrets.default]` (ADR 0123): where a secret an application
    /// names is kept when nothing binds it.
    pub secret_default: Option<muru_config::SecretDefault>,
    /// Log rotation (section 11.3), or none for external rotation.
    pub rotation: Option<crate::rotation::Policy>,
    /// The rotation keys in force as `muructl deployment show
    /// --effective` lists them, each with whether the file states it.
    pub rotation_layers: Vec<String>,
    /// Whether a log file renamed away has its writer reopen it, with no
    /// signal (`[logs] reopen_on_rename`, section 11.3).
    pub reopen_on_rename: bool,
    /// What each release's log relay queues and does when full (`[logs]
    /// output_queue` and `on_overflow`, section 11.3), taken when a host
    /// starts.
    pub relay: crate::host::RelaySettings,
    /// The Python logging defaults every release starts with, under its
    /// own (`[logging.python]`, section 11.4), taken when a host starts.
    pub python_logging: muru_config::PythonLogging,
    /// Which records the access log writes and how (`[logs]` access_log,
    /// access_log_exclude, access_log_format and access_log_query,
    /// section 11.2), and whether requests' CPU time is measured for them
    /// (`[metrics]` request_cpu, section 11.1), for every snapshot.
    pub access_log: muru_edge::access::Node,
    /// The file's request filters (section 11.2), for the node.
    pub request_filters: Vec<muru_common::filters::Filter>,
    /// Whether the daemon's standard streams carry the time (`[logs]
    /// timestamps`, section 11.8).
    pub timestamps: bool,
    /// Section 13.3: what SIGTERM means, and how a shutdown runs.
    pub shutdown: crate::shutdown::Policy,
    /// The service user named by the `[daemon]` table or `--user`
    /// (ADR 0026); `muru` when none is named.
    pub service_user: Option<String>,
    /// Whether `muructl debug exec` may run code in workers (section
    /// 11.7).
    pub debug_exec: bool,
    /// Whether development runs may open detours (section 9.13).
    pub detours: bool,
    /// `[daemon] services`: which services the node runs (section 9.17).
    pub services: muru_config::ServicesAccepted,
    /// Section 8.7: the variables of the daemon's own environment passed
    /// to a release's processes beside the base, by name or `PREFIX*`.
    pub pass_env: Vec<String>,
    /// `[places]`: the machine-wide named places (issue 1030), each
    /// directory absolute, a relative one taken from the file's
    /// directory, or a reference to another of them.
    pub places: muru_config::places::Bindings,
    /// `[vars]`: the machine-wide named values (issue 1042), each as
    /// written, a template of other machine-wide vars and of the
    /// machine-wide places.
    pub vars: muru_config::vars::Settings,
    /// `[daemon] keep_command_runs`: how many ended runs of each command
    /// are kept (issue 688).
    pub keep_command_runs: usize,
    /// `[daemon] keep_releases`: how many releases of an application
    /// that sets none of its own are kept beside the serving and
    /// rollback ones (issue 1157); none when every release is kept.
    pub keep_releases: Option<u32>,
    /// `[daemon] prune_cache`: whether the daemon prunes its cache
    /// after an upgrade and after releases are removed (issue 1202),
    /// with whether the file states it.
    pub prune_cache: (bool, bool),
    /// `[daemon.uv_cache]`: how the uv caches the daemon builds with are
    /// kept within bounds (issue 1257).
    pub uv_cache: crate::uv_cache::Settings,
    /// `[daemon] max_source_size`: the largest source archive stored,
    /// and the most one may unpack to, in bytes (issue 865).
    pub max_source_size: u64,
    /// `[daemon] disk_warning`: the room a file system the daemon writes
    /// to must have left (issue 1258).
    pub disk_warning: crate::filesystems::Threshold,
    /// `[daemon] local_names`: whether a user daemon answers
    /// `APP.localhost` on its loopback listeners (issue 1198).
    pub local_names: bool,
    /// The node's budget (section 7.4).
    pub budget: crate::budget::Budget,
    /// The `[tools]` table (section 8.4): uv and interpreter installs.
    pub tools: muru_config::Tools,
    /// The `[proxy]` table as the edge takes it (section 4.7).
    pub proxy: Option<pb::Proxy>,
    /// The `[compression]` table as the edge takes it (section 4.17).
    pub compression: pb::Compression,
    /// The node-wide `[error_pages]` table as the edge takes it (section
    /// 4.12).
    pub error_pages: Vec<pb::ErrorPage>,
    /// The node-wide `[error_override]` table as the edge takes it.
    pub error_override: Option<pb::ErrorOverride>,
    /// The file's client classes and rate limits (sections 4.14 and
    /// 4.15), with the directory their list files are relative to.
    pub client_rules: crate::clients::FileRules,
    /// Section 9.10 (issue 123): the named conditions the daemon's own
    /// file declares, checked.
    pub conditions: std::collections::BTreeMap<String, muru_config::Condition>,
    /// What the file sets that a daemon takes and that is probably not
    /// what was meant, each as a sentence. `read` logs them, and
    /// `muructl daemon config check` gives them (issue 1423).
    pub warnings: Vec<String>,
}

impl Overrides {
    /// The flags given, as a command line names them.
    pub fn flags(&self) -> Vec<String> {
        [
            ("--listen", self.listen.is_some()),
            ("--metrics", self.metrics.is_some()),
            ("--dashboard", self.dashboard.is_some()),
            ("--user", self.user.is_some()),
        ]
        .into_iter()
        .filter(|(_, given)| *given)
        .map(|(flag, _)| flag.to_owned())
        .collect()
    }
}

impl NodeSettings {
    /// Read and check the file at `path`, which need not exist, with the
    /// overrides laid over it. A file store without a path lives under
    /// `secrets_dir`, and a Unix socket listener named by a bare name is
    /// a socket under `run_dir`, the daemon's runtime directory.
    pub fn read(
        path: &Path,
        secrets_dir: &Path,
        run_dir: &Path,
        overrides: &Overrides,
    ) -> Result<Self, String> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(format!("reading {}: {error}", path.display())),
        };

        let settings = Self::check(&text, path, secrets_dir, run_dir, overrides)?;

        for warning in &settings.warnings {
            tracing::warn!("{warning}");
        }

        Ok(settings)
    }

    /// The settings a file with this text would give were it at `path`,
    /// checked as a start and a reload check it. The text need not be
    /// the file's: a command that changes the file checks what it is
    /// about to write (issue 894). Its `warnings` are left for the
    /// caller to give.
    pub fn check(
        text: &str,
        path: &Path,
        secrets_dir: &Path,
        run_dir: &Path,
        overrides: &Overrides,
    ) -> Result<Self, String> {
        let document = muru_config::Document::parse(text)
            .map_err(|error| format!("{}: {error}", path.display()))?;

        // ADR 0079: what the daemon serves is no part of its own file. A
        // table of that kind here was read and then ignored without a
        // word (issue 862).

        if let Some(table) = document.deployment_tables().first() {
            return Err(format!(
                "{}: {table} says what the daemon serves, which is not part of the daemon's own \
                 configuration: give it to muructl apply -f",
                path.display()
            ));
        }

        Self::from_document(&document, path, secrets_dir, run_dir, overrides)
    }

    /// The settings read only when the daemon starts, each as the reload
    /// names it and as a value to compare (section 10.3): a reload says
    /// which of them the file has changed since.
    pub fn at_start(&self) -> Vec<(&'static str, String)> {
        vec![
            ("[metrics] listen", format!("{:?}", self.metrics)),
            ("[dashboard] listen", format!("{:?}", self.dashboard)),
            ("[overlay_webhook]", format!("{:?}", self.overlay_webhook)),
            ("[daemon] user", format!("{:?}", self.service_user)),
            ("[daemon] detours", format!("{:?}", self.detours)),
            ("[daemon] local_names", format!("{:?}", self.local_names)),
        ]
    }

    /// The settings of a parsed file, checked, with the overrides laid
    /// over it. `run_dir` is the daemon's runtime directory, which a
    /// Unix socket listener named by a bare name is resolved in.
    pub fn from_document(
        document: &muru_config::Document,
        path: &Path,
        secrets_dir: &Path,
        run_dir: &Path,
        overrides: &Overrides,
    ) -> Result<Self, String> {
        // Issue 1161: the file's paths are absolute before anything
        // reads one, a relative one taken from the file's directory.

        let mut document = document.clone();
        absolute_paths(&mut document, path);
        let document = &document;

        // Section 4.2: each listener's address is resolved once, here,
        // and is what names the listener everywhere from now on.

        let resolved = resolved_listeners(document, run_dir)?;

        let (listeners, listener_sockets) = match overrides.listen {
            Some(listen) => (vec![(Address::from(listen), false)], Vec::new()),
            None => listeners_from(document, &resolved),
        };

        let tunnels = match overrides.listen {
            Some(_) => Vec::new(),
            None => tunnels_from(document, &resolved),
        };

        let proxy = document.proxy.as_ref().map(crate::daemon::proxy_message);

        // A [proxy] table the edge would refuse is refused here.

        if let Some(proxy) = &proxy {
            muru_edge::proxy::Trust::from_snapshot(proxy)
                .map_err(|error| format!("[proxy]: {error}"))?;
        }

        let compression = crate::daemon::compression_message(document.compression.as_ref())
            .map_err(|error| format!("[compression]: {error}"))?;
        let (error_pages, error_override) = crate::daemon::error_tables_message(
            &document.error_pages,
            document.error_override.as_ref(),
        )?;
        let daemon = document.daemon.as_ref();
        let budget =
            crate::budget::Budget::from_table(daemon.and_then(|table| table.budget.as_ref()))
                .map_err(|error| format!("[daemon.budget]: {error}"))?;
        let secrets = crate::secrets::Store::from_document(document, secrets_dir)
            .map_err(|error| format!("{error:#}"))?;
        let secret_default = document
            .secrets
            .as_ref()
            .and_then(|secrets| secrets.default.clone());

        if let Some(default) = &secret_default {
            default.check()?;

            let Some(store) = secrets.iter().find(|store| store.name == default.store) else {
                return Err(format!(
                    "[secrets.default] store = {:?} names no store of [secrets.store]",
                    default.store
                ));
            };

            // A file store's key is one file's name in its directory.

            if matches!(store.kind, crate::secrets::Kind::File(_))
                && (default.key.contains('/') || default.key.starts_with('.'))
            {
                return Err(format!(
                    "[secrets.default] key = {:?}: the store {} keeps each secret as a file \
                     of its directory, so a key has no / and does not start with a .; \
                     \"${{app:name}}.${{secret:name}}\" keeps each application's apart",
                    default.key, default.store
                ));
            }
        }

        let rotation = crate::rotation::Policy::from_table(document.logs.as_ref())
            .map_err(|error| format!("{error:#}"))?;
        let python_logging = document
            .logging
            .as_ref()
            .and_then(|logging| logging.python.clone())
            .unwrap_or_default();
        python_logging
            .check()
            .map_err(|error| format!("[logging.python] {error}"))?;
        let shutdown = crate::shutdown::Policy::from_table(
            document.shutdown.as_ref(),
            crate::shutdown::is_main_process(),
        )
        .map_err(|error| format!("[shutdown]: {error}"))?;
        let overlay_webhook = document
            .overlay_webhook
            .as_ref()
            .map(crate::triggers::Webhook::from_config)
            .transpose()
            .map_err(|error| format!("[overlay_webhook]: {error}"))?;

        // Section 13.18: a tunnel's token is in a store the file
        // declares, known here and not when its agent first starts.

        for tunnel in &tunnels {
            if !secrets.iter().any(|store| store.name == tunnel.token.store) {
                return Err(format!(
                    "listener tunnel {}: token store = {:?} names no store of [secrets.store]",
                    tunnel.name, tunnel.token.store
                ));
            }
        }

        let mut warnings = Vec::new();
        let conditions = checked_conditions(&document.condition, &mut warnings)?;

        Ok(Self {
            listeners,
            listener_sockets,
            tunnels,
            limits: limits_from(document)?,
            caps_stated: crate::caps::node_stated(document.limits.as_ref()),
            h2c: h2c_from(document, &resolved)?,
            listener_limits: listener_limits_from(document, &resolved)?,
            listener_proxies: listener_proxies_from(document, &resolved)?,
            listener_certificates: listener_certificates_from(document)?,
            metrics: metrics_from(document, overrides.metrics)?,
            dashboard: dashboard_from(document, overrides.dashboard)?,
            sinks: sinks_from(document)?,
            events: event_retention_from(document)?,
            overlay_webhook,
            secrets,
            secret_default,
            rotation_layers: rotation_layers(document.logs.as_ref(), rotation.as_ref()),
            rotation,
            reopen_on_rename: document
                .logs
                .as_ref()
                .and_then(|logs| logs.reopen_on_rename)
                .unwrap_or(true),
            relay: relay_from(document)?,
            python_logging,
            access_log: access_log_from(document)?,
            request_filters: muru_config::read_request_filters(
                &document.request_filter,
                muru_common::filters::Level::Operator,
            )?,
            timestamps: document
                .logs
                .as_ref()
                .and_then(|logs| logs.timestamps)
                .unwrap_or(false),
            shutdown,
            service_user: overrides
                .user
                .clone()
                .or_else(|| daemon.and_then(|table| table.user.clone())),
            debug_exec: daemon.and_then(|table| table.debug_exec).unwrap_or(false),
            detours: daemon.and_then(|table| table.detours).unwrap_or(false),
            services: daemon.and_then(|table| table.services).unwrap_or_default(),
            pass_env: pass_env_from(daemon)?,
            places: places_from(document, path)?,
            vars: vars_from(document, path)?,
            keep_command_runs: keep_command_runs_from(daemon)?,
            keep_releases: daemon.and_then(|table| table.keep_releases),
            prune_cache: (
                daemon.and_then(|table| table.prune_cache).unwrap_or(false),
                daemon.is_some_and(|table| table.prune_cache.is_some()),
            ),
            uv_cache: crate::uv_cache::Settings::from_table(
                daemon.and_then(|table| table.uv_cache.as_ref()),
            )?,
            max_source_size: max_source_size_from(daemon)?,
            disk_warning: disk_warning_from(daemon)?,
            local_names: daemon.and_then(|table| table.local_names).unwrap_or(true),
            budget,
            tools: document.tools.clone().unwrap_or_default(),
            proxy,
            compression,
            error_pages,
            error_override,
            client_rules: crate::clients::FileRules {
                classes: document.client_class.clone(),
                limits: document.rate_limit.clone(),
                directory: config_directory(path),
            },
            conditions,
            warnings,
        })
    }
}

impl NodeSettings {
    /// What the file says of request filters.
    pub fn filters(&self) -> crate::filters::File {
        crate::filters::File {
            filters: self.request_filters.clone(),
            logs: self.access_log.clone(),
        }
    }
}

/// The directory the daemon's file is in, which its list files are
/// relative to.
pub fn config_directory(path: &Path) -> PathBuf {
    path.parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

/// Make every path the daemon's own file names absolute (issue 1161): a
/// relative one is taken from the file's directory, as `[places]` and
/// the lists of client classes are, so that it names the same file
/// whichever directory the daemon was started in. The keys are a secret
/// store's `path`, an event sink's and the overlay webhook's
/// `secret_file`, an error page's `file`, and `uv`, `uv_config`,
/// `python_install_dir` and `wheel_dir` in `[tools]`. A `uv` with no
/// directory in it stays a name looked up on PATH, as `MURU_UV` has it.
pub fn absolute_paths(document: &mut muru_config::Document, path: &Path) {
    let directory = config_directory(path);
    let directory = std::path::absolute(&directory).unwrap_or(directory);

    let absolute = |value: &mut String| {
        if !value.is_empty() && Path::new(value.as_str()).is_relative() {
            *value = directory.join(value.as_str()).display().to_string();
        }
    };

    for store in document
        .secrets
        .iter_mut()
        .flat_map(|secrets| secrets.store.values_mut())
    {
        store.path.iter_mut().for_each(absolute);
    }

    for sink in document
        .events
        .iter_mut()
        .flat_map(|events| events.sink.iter_mut())
    {
        sink.secret_file.iter_mut().for_each(absolute);
    }

    if let Some(webhook) = &mut document.overlay_webhook {
        webhook.secret_file.iter_mut().for_each(absolute);
    }

    for page in document.error_pages.values_mut() {
        page.file.iter_mut().for_each(absolute);
    }

    for listener in &mut document.listener {
        if let muru_config::ListenerTls::Certificate(muru_config::Certificate::Files(files)) =
            &mut listener.tls
        {
            absolute(&mut files.certificate);
            absolute(&mut files.key);
        }
    }

    if let Some(tools) = &mut document.tools {
        if let Some(uv) = &mut tools.uv
            && Path::new(uv.as_str()).components().count() > 1
        {
            absolute(uv);
        }

        tools.uv_config.iter_mut().for_each(absolute);
        tools.python_install_dir.iter_mut().for_each(absolute);
        tools.wheel_dir.iter_mut().for_each(absolute);
    }
}

/// Where the daemon serves plain HTTP when its file names no listener. It
/// is not `muructl run`'s 8080, so a user daemon and a development run can
/// be up on one machine at once.
pub const DEFAULT_LISTENER: &str = "127.0.0.1:9080";

/// The address of each `[[listener]]` of the file, in order, as it is
/// named once resolved (section 4.2): a Unix socket by its absolute
/// path, a bare name being a socket in the directory `l` of the runtime
/// directory, and a tunnel listener by the socket Muru makes for it,
/// `NAME.sock` in the directory `t` (section 13.18). The keys that go
/// with a listener's kind are checked, and the length of a socket's
/// path, which a bind would refuse with an error that says nothing of
/// it.
pub fn resolved_listeners(
    document: &muru_config::Document,
    run_dir: &Path,
) -> Result<Vec<Address>, String> {
    let directory = run_dir.join(crate::listen::LISTENERS_DIR);
    let mut resolved: Vec<Address> = Vec::new();

    for listener in &document.listener {
        if let Some(tunnel) = listener.tunneled()? {
            let address = Address::Unix(tunnel_socket(run_dir, tunnel.name()));

            // The socket of the agent's log relay is the longer path of
            // the two the tunnel has in the runtime directory.

            let relay = run_dir
                .join(crate::listen::TUNNELS_DIR)
                .join(tunnel.name())
                .join("relay-0.sock");

            for path in address.unix().into_iter().chain([relay.as_path()]) {
                muru_config::listen::check_path_length(path).map_err(|error| {
                    format!(
                        "listener {}: {error}; give a shorter run directory with --run-dir or \
                         MURU_RUN_DIR",
                        listener.label()
                    )
                })?;
            }

            // The agent runs in a directory of Muru's own, so a command
            // that is a path says where it is from the root.

            if let Some(command) = &tunnel.command
                && command.contains('/')
                && !command.starts_with('/')
            {
                return Err(format!(
                    "listener {}: command = {command:?} is a relative path: the daemon's \
                     tunnel takes a name found on PATH or an absolute path",
                    listener.label()
                ));
            }

            if resolved.contains(&address) {
                return Err(format!(
                    "listener {}: the name is given twice: each tunnel listener has a name of \
                     its own, and one without a name is called {}",
                    listener.label(),
                    muru_config::TUNNEL_NAME
                ));
            }

            resolved.push(address);
            continue;
        }

        let address = listener.written()?.resolve(&directory);

        if let Some(path) = address.unix() {
            muru_config::listen::check_path_length(path).map_err(|error| {
                format!(
                    "listener address {:?}: {error}; give a shorter path, or a shorter run \
                     directory with --run-dir or MURU_RUN_DIR",
                    listener.address
                )
            })?;

            // Section 13.8: the directory of the tunnels' sockets is
            // Muru's own, so no listener's path is in it.

            if path.parent() == Some(run_dir.join(crate::listen::TUNNELS_DIR).as_path()) {
                return Err(format!(
                    "listener address {:?} is in the directory Muru keeps the sockets of \
                     tunnel listeners in; give another path, or a tunnel table in place of \
                     the address",
                    listener.address
                ));
            }
        }

        if resolved.contains(&address) {
            return Err(format!(
                "listener address {:?} is given twice: {address} is one listener",
                listener.address
            ));
        }

        resolved.push(address);
    }

    Ok(resolved)
}

/// The listeners of the file, or plain HTTP on the default address, and
/// the files of those that are Unix sockets.
fn listeners_from(
    document: &muru_config::Document,
    resolved: &[Address],
) -> (Vec<(Address, bool)>, Vec<crate::listen::SocketFile>) {
    if document.listener.is_empty() {
        let default: SocketAddr = DEFAULT_LISTENER.parse().expect("a literal address");
        return (vec![(Address::Tcp(default), false)], Vec::new());
    }

    let mut listeners = Vec::new();
    let mut sockets = Vec::new();

    for (listener, address) in document.listener.iter().zip(resolved) {
        if let Some(path) = address.unix() {
            // Section 13.18: a tunnel's socket is its agent's alone to
            // connect to, the service user's.

            let mode = match &listener.tunnel {
                Some(_) => TUNNEL_SOCKET_MODE,
                None => listener.socket_mode(),
            };

            sockets.push(crate::listen::SocketFile {
                path: path.to_path_buf(),
                owner: listener.owner.clone(),
                group: listener.group.clone(),
                mode,
                group_of_directory: false,
            });
        }

        listeners.push((address.clone(), listener.tls.on()));
    }

    (listeners, sockets)
}

/// The socket of the tunnel listener called `name`, under a runtime
/// directory (section 13.18).
pub fn tunnel_socket(run_dir: &Path, name: &str) -> PathBuf {
    run_dir
        .join(crate::listen::TUNNELS_DIR)
        .join(format!("{name}.sock"))
}

/// The tunnels of the file's tunnel listeners, each with its socket.
fn tunnels_from(document: &muru_config::Document, resolved: &[Address]) -> Vec<TunnelSetting> {
    document
        .listener
        .iter()
        .zip(resolved)
        .filter_map(|(listener, address)| {
            let tunnel = listener.tunnel.as_ref()?;

            Some(TunnelSetting {
                name: tunnel.name().to_owned(),
                socket: address.unix()?.to_path_buf(),
                provider: tunnel.provider.unwrap_or_default(),
                token: tunnel.token.clone(),
                command: tunnel.command.clone(),
                args: tunnel.args.clone(),
            })
        })
        .collect()
}

/// The metrics address: the override, else the [metrics] table's listen
/// address, else none.
fn metrics_from(
    document: &muru_config::Document,
    flag: Option<SocketAddr>,
) -> Result<Option<SocketAddr>, String> {
    if let Some(flag) = flag {
        return Ok(Some(muru_config::listen::canonical(flag)));
    }

    let listen = document
        .metrics
        .as_ref()
        .and_then(|metrics| metrics.listen.as_deref());

    match listen {
        Some(address) => Ok(Some(muru_config::listen::tcp(address).map_err(|_| {
            format!("[metrics] listen = {address:?} is not an address such as 127.0.0.1:9464")
        })?)),
        None => Ok(None),
    }
}

/// The dashboard address: the override, else the [dashboard] table's
/// listen address, else none; loopback only, as section 10.7 has it.
fn dashboard_from(
    document: &muru_config::Document,
    flag: Option<SocketAddr>,
) -> Result<Option<SocketAddr>, String> {
    let address = match flag {
        Some(address) => Some(muru_config::listen::canonical(address)),
        None => document
            .dashboard
            .as_ref()
            .and_then(|dashboard| dashboard.listen.as_deref())
            .map(|address| {
                muru_config::listen::tcp(address).map_err(|_| {
                    format!(
                        "[dashboard] listen = {address:?} is not an address such as 127.0.0.1:8090"
                    )
                })
            })
            .transpose()?,
    };

    if let Some(address) = address
        && !address.ip().is_loopback()
    {
        return Err(format!(
            "the dashboard is only served on loopback addresses, not {address}"
        ));
    }

    Ok(address)
}

/// The event sinks of the file, checked, with their secrets read.
fn sinks_from(document: &muru_config::Document) -> Result<Vec<crate::sinks::Webhook>, String> {
    let mut sinks: Vec<crate::sinks::Webhook> = Vec::new();

    for sink in document.events.iter().flat_map(|events| &events.sink) {
        let webhook = crate::sinks::Webhook::from_config(sink)
            .map_err(|error| format!("[[events.sink]]: {error}"))?;

        if sinks.iter().any(|seen| seen.name == webhook.name) {
            return Err(format!(
                "[[events.sink]]: two sinks are named {}",
                webhook.name
            ));
        }

        sinks.push(webhook);
    }

    Ok(sinks)
}

/// A duration in the largest unit that states it exactly, as the
/// configuration writes one: `7d`, `36h`, `90m`, else as
/// [`muru_config::format_duration`] has it.
pub(crate) fn duration_text(duration: Duration) -> String {
    let seconds = duration.as_secs();

    if duration.subsec_nanos() != 0 || seconds == 0 {
        return muru_config::format_duration(duration);
    }

    [(86_400, "d"), (3600, "h"), (60, "m")]
        .into_iter()
        .find(|(unit, _)| seconds.is_multiple_of(*unit))
        .map_or_else(
            || format!("{seconds}s"),
            |(unit, suffix)| format!("{}{suffix}", seconds / unit),
        )
}

/// Where a setting of the node's comes from, as `muructl deployment show
/// --effective` names it: the daemon's file when that states it.
pub(crate) fn node_layer(stated: bool) -> &'static str {
    match stated {
        true => "daemon configuration",
        false => "default",
    }
}

/// The line `muructl deployment show --effective` gives for the
/// pruning of the daemon's cache (issue 1202), with whether the
/// daemon's file states it.
pub fn prune_cache_layer((prune, stated): (bool, bool)) -> String {
    format!(
        "node: [daemon] prune_cache = {prune} ({})",
        node_layer(stated)
    )
}

/// The lines `muructl deployment show --effective` gives for how long
/// events are kept, each with whether the daemon's file states it.
pub fn event_retention_layers(retention: &crate::store::EventRetention) -> Vec<String> {
    vec![
        format!(
            "node: [events] keep = {} ({})",
            duration_text(retention.keep),
            node_layer(retention.keep_stated)
        ),
        format!(
            "node: [events] max_count = {} ({})",
            retention.max_count,
            node_layer(retention.max_count_stated)
        ),
    ]
}

/// The lines `muructl deployment show --effective` gives for the
/// rotation of the node's logs (issue 1260): each key of the policy in
/// force with whether the daemon's file states it, or `rotate` alone
/// when rotation is external.
fn rotation_layers(
    table: Option<&muru_config::Logs>,
    policy: Option<&crate::rotation::Policy>,
) -> Vec<String> {
    use crate::rotation::{Compress, Every};

    let stated = |pick: fn(&muru_config::Logs) -> bool| node_layer(table.is_some_and(pick));
    let rotate = stated(|logs| logs.rotate.is_some());

    let Some(policy) = policy else {
        return vec![format!("node: [logs] rotate = external ({rotate})")];
    };

    let every = match policy.every {
        Every::Off => "off",
        Every::Hourly => "hourly",
        Every::Daily => "daily",
        Every::Weekly => "weekly",
    };

    let compress = match policy.compress {
        Compress::Off => "off",
        Compress::Zstd => "zstd",
        Compress::Gzip => "gzip",
    };

    // A count left out means 14, or no limit by count beside an age.

    let keep = match (policy.keep, table.is_some_and(|logs| logs.keep.is_some())) {
        (Some(keep), stated) => format!("{keep} ({})", node_layer(stated)),
        (None, _) => "no limit (max_age is set)".to_owned(),
    };

    vec![
        format!("node: [logs] rotate = built-in ({rotate})"),
        format!(
            "node: [logs] size = {} ({})",
            policy
                .size
                .map_or_else(|| "none".to_owned(), muru_config::format_size),
            stated(|logs| logs.size.is_some())
        ),
        format!(
            "node: [logs] every = {every} ({})",
            stated(|logs| logs.every.is_some())
        ),
        format!("node: [logs] keep = {keep}"),
        format!(
            "node: [logs] max_age = {} ({})",
            policy
                .max_age
                .map_or_else(|| "none".to_owned(), duration_text),
            stated(|logs| logs.max_age.is_some())
        ),
        format!(
            "node: [logs] compress = {compress} ({})",
            stated(|logs| logs.compress.is_some())
        ),
    ]
}

/// How long events are kept, from the `[events]` table, with the
/// defaults for what it leaves out.
fn event_retention_from(
    document: &muru_config::Document,
) -> Result<crate::store::EventRetention, String> {
    let mut retention = crate::store::EventRetention::default();

    let Some(events) = &document.events else {
        return Ok(retention);
    };

    if let Some(text) = &events.keep {
        retention.keep =
            muru_config::parse_duration(text).map_err(|error| format!("[events] keep: {error}"))?;
        retention.keep_stated = true;

        if retention.keep.is_zero() {
            return Err("[events] keep must be more than nothing, for example 7d".to_owned());
        }
    }

    if let Some(max_count) = events.max_count {
        retention.max_count = max_count;
        retention.max_count_stated = true;

        if max_count == 0 {
            return Err("[events] max_count must be at least 1".to_owned());
        }
    }

    Ok(retention)
}

/// Section 6.13: the listeners that limit cleartext HTTP/2, checked.
fn h2c_from(
    document: &muru_config::Document,
    resolved: &[Address],
) -> Result<Vec<pb::H2cPolicy>, String> {
    let mut policies = Vec::new();

    for (listener, address) in document.listener.iter().zip(resolved) {
        let Some(allowed) = &listener.h2c else {
            continue;
        };

        if listener.tls.on() {
            return Err(format!(
                "listener {}: h2c is for a listener without TLS, where HTTP/2 is cleartext",
                listener.address
            ));
        }

        muru_edge::proxy::Networks::parse(allowed)
            .map_err(|error| format!("listener {}: h2c: {error}", listener.address))?;
        policies.push(pb::H2cPolicy {
            listener: address.to_string(),
            allowed: allowed.clone(),
        });
    }

    Ok(policies)
}

/// Section 4.3: each TLS listener's own certificate, its form checked.
/// Whether a store entry is there is the daemon's to check, which knows
/// its store.
pub fn listener_certificates_from(
    document: &muru_config::Document,
) -> Result<Vec<(SocketAddr, muru_config::Certificate)>, String> {
    let mut all = Vec::new();

    for listener in &document.listener {
        let Some(certificate) = listener.tls.certificate() else {
            continue;
        };

        certificate
            .check()
            .map_err(|error| format!("listener {}: {error}", listener.address))?;

        // A listener's own certificate means TLS, which a Unix socket
        // listener is refused before this.

        let address = muru_config::listen::tcp(&listener.address)
            .map_err(|_| format!("listener address {:?} is not IP:PORT", listener.address))?;
        all.push((address, certificate.clone()));
    }

    Ok(all)
}

/// Section 4.7: each listener's own `proxy` table as the snapshot carries
/// it, checked as the `[proxy]` table is.
fn listener_proxies_from(
    document: &muru_config::Document,
    resolved: &[Address],
) -> Result<Vec<pb::ListenerProxy>, String> {
    let mut all = Vec::new();

    for (listener, address) in document.listener.iter().zip(resolved) {
        let Some(table) = &listener.proxy else {
            continue;
        };

        let proxy = crate::daemon::proxy_message(table);
        muru_edge::proxy::Trust::from_snapshot(&proxy)
            .map_err(|error| format!("listener {}: proxy: {error}", listener.address))?;
        all.push(pb::ListenerProxy {
            listener: address.to_string(),
            proxy: Some(proxy),
        });
    }

    Ok(all)
}

/// Section 4.18: each listener's own `limits` table as the snapshot
/// carries it, checked as the `[limits]` table's same keys are.
fn listener_limits_from(
    document: &muru_config::Document,
    resolved: &[Address],
) -> Result<Vec<pb::ListenerLimits>, String> {
    let mut all = Vec::new();

    for (listener, resolved) in document.listener.iter().zip(resolved) {
        let Some(table) = &listener.limits else {
            continue;
        };

        let address = listener.label();
        let label = |key: &str| format!("listener {address}: limits.{key}");
        let mut limits = muru_edge::ListenerLimits::default();

        if let Some(size) = &table.max_header_bytes {
            let bytes = muru_config::parse_size(size)
                .map_err(|error| format!("{}: {error}", label("max_header_bytes")))?;
            limits.max_header_bytes =
                Some(usize::try_from(bytes).map_err(|_| {
                    format!("{} = {size:?} is too large", label("max_header_bytes"))
                })?);
        }

        limits.max_headers = table.max_headers;

        if table.max_connections == Some(0) {
            return Err(format!("{} must be at least 1", label("max_connections")));
        }

        limits.max_connections = table.max_connections;
        limits.max_connections_per_client = table.max_connections_per_client;
        limits.max_requests_per_connection = table.max_requests_per_connection;
        limits.http2_max_concurrent_streams = table
            .http2
            .as_ref()
            .and_then(|http2| http2.max_concurrent_streams);

        if limits.http2_max_concurrent_streams == Some(0) {
            return Err(format!(
                "{} must be at least 1",
                label("http2.max_concurrent_streams")
            ));
        }

        for (key, value, field) in [
            (
                "header_read_timeout",
                &table.header_read_timeout,
                &mut limits.header_read_timeout,
            ),
            (
                "keep_alive_timeout",
                &table.keep_alive_timeout,
                &mut limits.keep_alive_timeout,
            ),
            (
                "keep_alive_timeout_proxy",
                &table.keep_alive_timeout_proxy,
                &mut limits.keep_alive_timeout_proxy,
            ),
        ] {
            if let Some(text) = value {
                *field = Some(
                    muru_config::parse_duration(text)
                        .map_err(|error| format!("{}: {error}", label(key)))?,
                );
            }
        }

        if !limits.is_empty() {
            all.push(limits.to_message(&resolved.to_string()));
        }
    }

    Ok(all)
}

/// What each release's log relay queues and does when full, from the
/// [logs] table.
fn relay_from(document: &muru_config::Document) -> Result<crate::host::RelaySettings, String> {
    let mut settings = crate::host::RelaySettings::default();
    let Some(logs) = &document.logs else {
        return Ok(settings);
    };

    if let Some(text) = &logs.on_overflow {
        settings.overflow =
            crate::relay::Overflow::parse(text).map_err(|error| format!("[logs] {error}"))?;
    }

    if let Some(text) = &logs.output_queue {
        let bytes = muru_config::parse_size(text)
            .map_err(|error| format!("[logs] output_queue: {error}"))?;

        if bytes < crate::relay::MIN_QUEUE as u64 {
            return Err(format!("[logs] output_queue = {text:?} is less than 64KB"));
        }

        settings.queue = usize::try_from(bytes)
            .map_err(|_| format!("[logs] output_queue = {text:?} is too large"))?;
    }

    Ok(settings)
}

/// Which records the access log writes, from the [logs] table, with the
/// defaults for what it leaves out, and whether requests' CPU time is
/// measured for them, from the [metrics] table.
fn access_log_from(document: &muru_config::Document) -> Result<muru_edge::access::Node, String> {
    let request_cpu = document
        .metrics
        .as_ref()
        .and_then(|metrics| metrics.request_cpu);
    let mut node = muru_edge::access::Node {
        no_request_cpu: request_cpu == Some(false),
        ..muru_edge::access::Node::default()
    };

    let Some(logs) = &document.logs else {
        return Ok(node);
    };

    let include = logs.access_log.as_ref().map(muru_config::FilterNames::list);
    muru_config::check_access_log(include, &logs.access_log_exclude)
        .map_err(|error| format!("[logs] {error}"))?;

    // The lists are for the whole node, so they name its filters alone,
    // and compare the path the client sent.

    let listed =
        |texts: &[String]| muru_edge::access::listed(texts, Reach::Operator, PathOf::Client);

    node.include = listed(include.unwrap_or_default());
    node.exclude = listed(&logs.access_log_exclude);

    muru_config::check_access_log_format(logs.access_log_format.as_deref())
        .map_err(|error| format!("[logs] {error}"))?;

    if let Some(format) = logs
        .access_log_format
        .as_deref()
        .and_then(muru_edge::access::Format::parse)
    {
        node.format = format;
    }

    muru_config::check_access_log_query(logs.access_log_query.as_deref())
        .map_err(|error| format!("[logs] {error}"))?;

    if let Some(query) = logs
        .access_log_query
        .as_deref()
        .and_then(muru_edge::access::Query::parse)
    {
        node.query = query;
    }

    Ok(node)
}

/// The daemon's own file's conditions, each of which must read, with
/// what their check warns of added to `warnings`.
fn checked_conditions(
    conditions: &std::collections::BTreeMap<String, muru_config::Condition>,
    warnings: &mut Vec<String>,
) -> Result<std::collections::BTreeMap<String, muru_config::Condition>, String> {
    for (name, condition) in conditions {
        warnings.extend(muru_config::condition::check(name, condition)?);
    }

    Ok(conditions.clone())
}

/// `[daemon] keep_command_runs`, at least 1.
fn keep_command_runs_from(daemon: Option<&muru_config::Daemon>) -> Result<usize, String> {
    match daemon.and_then(|table| table.keep_command_runs) {
        None => Ok(crate::runs::DEFAULT_KEEP),
        Some(0) => Err("[daemon] keep_command_runs must be at least 1".to_owned()),
        Some(keep) => Ok(keep as usize),
    }
}

/// `[daemon] disk_warning`, or the default.
fn disk_warning_from(
    daemon: Option<&muru_config::Daemon>,
) -> Result<crate::filesystems::Threshold, String> {
    let text = daemon
        .and_then(|table| table.disk_warning.as_deref())
        .unwrap_or(crate::filesystems::DEFAULT_WARNING);

    crate::filesystems::Threshold::parse(text)
        .map_err(|error| format!("[daemon] disk_warning: {error}"))
}

/// `[daemon] max_source_size` in bytes, or the default.
fn max_source_size_from(daemon: Option<&muru_config::Daemon>) -> Result<u64, String> {
    match daemon.and_then(|table| table.max_source_size.as_deref()) {
        None => Ok(crate::sources::DEFAULT_MAX_SIZE),
        Some(size) => match muru_config::parse_size(size) {
            Ok(0) => Err("[daemon] max_source_size must be more than 0".to_owned()),
            Ok(bytes) => Ok(bytes),
            Err(error) => Err(format!("[daemon] max_source_size: {error}")),
        },
    }
}

/// The `[daemon] pass_env` entries: variable names, each optionally
/// with a `*` suffix, and none of Muru's own.
fn pass_env_from(daemon: Option<&muru_config::Daemon>) -> Result<Vec<String>, String> {
    let entries = daemon
        .map(|table| table.pass_env.clone())
        .unwrap_or_default();

    crate::commands::check_pass_env(&entries).map_err(|error| format!("[daemon] {error}"))?;

    Ok(entries)
}

/// The `[places]` table (issue 1030): each directory absolute, a
/// relative one taken from the file's directory, or a reference to
/// another place of the table. A place Muru provides an application
/// cannot be referred to here, since the table is no one application's.
fn places_from(
    document: &muru_config::Document,
    path: &Path,
) -> Result<muru_config::places::Bindings, String> {
    let directory = config_directory(path);
    let directory = std::path::absolute(&directory).unwrap_or(directory);
    let mut places = muru_config::places::Bindings::new();

    muru_config::places::bind(
        &mut places,
        &document.places,
        &directory,
        "[places]",
        muru_config::places::Paths::Any,
    )?;

    for (name, place) in &places {
        let Some((other, _)) = muru_config::places::reference(&place.value) else {
            continue;
        };

        if !places.contains_key(other) {
            return Err(format!(
                "[places] {name}: {:?} refers to {other}, which is not a place of this table; a \
                 machine-wide place is a path or a reference to another of them",
                place.value
            ));
        }
    }

    // A cycle among them is said here, at the file, rather than by the
    // first release that reaches one.

    let none = std::collections::BTreeMap::new();

    for name in places.keys() {
        muru_config::places::resolve_named(
            &muru_config::places::Sources {
                declared: &none,
                bound: &places,
                shared: None,
                used: &[],
                refuse_unused: false,
            },
            Path::new("/"),
            &muru_config::places::Provided::default(),
            &|_| String::new(),
        )
        .map_err(|error| format!("[places] {name}: {error}"))?;
    }

    Ok(places)
}

/// The `[vars]` table (issue 1042): each value a template that refers
/// to other vars of the table and to the places of `[places]` alone,
/// since the table is no one application's. A value that cannot be
/// resolved from the two tables, a cycle among them included, is said
/// here, at the file, rather than by the first release that reaches it.
fn vars_from(
    document: &muru_config::Document,
    path: &Path,
) -> Result<muru_config::vars::Settings, String> {
    let mut vars = muru_config::vars::Settings::new();
    muru_config::vars::set(&mut vars, &document.vars, "[vars]")?;

    let places = crate::places::shared_named(&places_from(document, path)?);
    crate::places::shared_vars(&vars, &places)?;

    Ok(vars)
}

/// The edge limits from the [limits] table, with the defaults for the
/// rest.
fn limits_from(document: &muru_config::Document) -> Result<muru_edge::Limits, String> {
    let mut limits = muru_edge::Limits::default();
    let Some(table) = &document.limits else {
        return Ok(limits);
    };

    if let Some(size) = &table.max_header_bytes {
        limits.max_header_bytes = usize::try_from(muru_config::parse_size(size)?)
            .map_err(|_| format!("[limits] max_header_bytes = {size:?} is too large"))?;
    }

    if let Some(count) = table.max_headers {
        limits.max_headers = count;
    }

    if let Some(count) = table.max_connections {
        if count == 0 {
            return Err("[limits] max_connections must be at least 1".to_owned());
        }

        limits.max_connections = count;
    }

    if let Some(count) = table.max_connections_per_client {
        limits.max_connections_per_client = count;
    }

    if let Some(count) = table.max_queued_requests {
        limits.max_queued_requests = count;
    }

    if let Some(count) = table.max_requests_per_connection {
        limits.max_requests_per_connection = count;
    }

    if let Some(size) = &table.spool_quota {
        limits.spool_quota = muru_config::parse_size(size)?;
    }

    if let Some(count) = table
        .http2
        .as_ref()
        .and_then(|http2| http2.max_concurrent_streams)
    {
        if count == 0 {
            return Err("[limits.http2] max_concurrent_streams must be at least 1".to_owned());
        }

        limits.http2_max_concurrent_streams = count;
    }

    for (value, field) in [
        (&table.header_read_timeout, &mut limits.header_read_timeout),
        (&table.keep_alive_timeout, &mut limits.keep_alive_timeout),
        (
            &table.keep_alive_timeout_proxy,
            &mut limits.keep_alive_timeout_proxy,
        ),
    ] {
        if let Some(text) = value {
            *field = muru_config::parse_duration(text)?;
        }
    }

    // Section 4.6: the limits an application may ask for are the
    // node's caps here, over the built-in ones.

    let mut caps = muru_edge::RequestValues::CAPS;

    if let Some(size) =
        muru_config::check_request_limits(None, None, table.websocket_max_message_size.as_deref())
            .map_err(|error| format!("[limits] {error}"))?
            .websocket_max_message_size
    {
        caps.websocket_max_message_size = size;
    }

    if let Some(size) = &table.max_body_size {
        caps.max_body_size = muru_config::parse_size(size)?;

        if caps.max_body_size == 0 {
            return Err("[limits] max_body_size must be at least 1 byte".to_owned());
        }
    }

    for (key, value, field) in [
        (
            "queue_timeout",
            &table.queue_timeout,
            &mut caps.queue_timeout,
        ),
        (
            "request_deadline",
            &table.request_deadline,
            &mut caps.request_deadline,
        ),
        (
            "body_idle_timeout",
            &table.body_idle_timeout,
            &mut caps.body_idle_timeout,
        ),
        (
            "response_idle_timeout",
            &table.response_idle_timeout,
            &mut caps.response_idle_timeout,
        ),
    ] {
        if let Some(text) = value {
            *field = muru_config::parse_duration(text)?;

            if field.is_zero() {
                return Err(format!("[limits] {key} must be more than 0"));
            }
        }
    }

    Ok(limits.with_caps(caps))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(text: &str) -> Result<NodeSettings, String> {
        let document = muru_config::Document::parse(text).expect("a parsable document");
        NodeSettings::from_document(
            &document,
            Path::new("/etc/muru/muru.toml"),
            Path::new("/var/lib/muru/secrets"),
            Path::new("/run/muru"),
            &Overrides::default(),
        )
    }

    #[test]
    fn a_relative_path_in_the_file_is_taken_from_the_files_directory() {
        // Issue 1161: each key names the same file whichever directory
        // the daemon starts in, and an absolute path is left alone.

        let mut document = muru_config::Document::parse(
            "[overlay_webhook]\nlisten = '127.0.0.1:9466'\nsecret_file = 'hook.secret'\n\
             [secrets.store.local]\nkind = 'file'\npath = 'secrets/local'\n\
             [[events.sink]]\nname = 'out'\nurl = 'http://127.0.0.1:1/'\n\
             secret_file = '/run/keys/out'\n\
             [error_pages]\n503 = { file = 'pages/503.html' }\n\
             [tools]\nuv = 'bin/uv'\nuv_config = 'uv.toml'\nwheel_dir = 'wheels'\n\
             python_install_dir = 'pythons'\n",
        )
        .expect("a parsable document");
        absolute_paths(&mut document, Path::new("/etc/muru/muru.toml"));

        let webhook = document.overlay_webhook.as_ref().expect("the webhook");
        assert_eq!(
            webhook.secret_file.as_deref(),
            Some("/etc/muru/hook.secret")
        );

        let secrets = document.secrets.as_ref().expect("the stores");
        assert_eq!(
            secrets.store["local"].path.as_deref(),
            Some("/etc/muru/secrets/local")
        );

        let events = document.events.as_ref().expect("the sinks");
        assert_eq!(events.sink[0].secret_file.as_deref(), Some("/run/keys/out"));
        assert_eq!(
            document.error_pages["503"].file.as_deref(),
            Some("/etc/muru/pages/503.html")
        );

        let tools = document.tools.as_ref().expect("the tools");
        assert_eq!(tools.uv.as_deref(), Some("/etc/muru/bin/uv"));
        assert_eq!(tools.uv_config.as_deref(), Some("/etc/muru/uv.toml"));
        assert_eq!(tools.wheel_dir.as_deref(), Some("/etc/muru/wheels"));
        assert_eq!(
            tools.python_install_dir.as_deref(),
            Some("/etc/muru/pythons")
        );

        // A uv with no directory in it is a name looked up on PATH, and
        // the settings read from the file carry the absolute paths.

        let read = settings("[tools]\nuv = 'uv'\nwheel_dir = 'wheels'\n").expect("valid");
        assert_eq!(read.tools.uv.as_deref(), Some("uv"));
        assert_eq!(read.tools.wheel_dir.as_deref(), Some("/etc/muru/wheels"));
        assert!(settings("[error_pages]\n503 = { file = 'pages/503.html' }\n").is_ok());
    }

    #[test]
    fn the_daemons_file_holds_nothing_the_daemon_serves() {
        // Issue 862: an application, a host, a route, an upstream or an
        // overlay in the file was read and then ignored without a word.

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("muru.toml");
        let read = |text: &str| {
            std::fs::write(&path, text).unwrap();
            NodeSettings::read(
                &path,
                directory.path(),
                directory.path(),
                &Overrides::default(),
            )
        };

        for (text, table) in [
            ("[app.shop]\ndata_dir = '/srv/shop'\n", "[app.shop]"),
            ("[host.shop]\nnames = ['shop.test']\n", "[host.shop]"),
            ("[[route]]\nhost = 'shop'\napp = 'shop'\n", "[[route]]"),
            (
                "[upstream.legacy]\naddresses = ['127.0.0.1:9000']\n",
                "[upstream.legacy]",
            ),
            (
                "[service.redis]\ncommand = ['redis-server']\n",
                "[service.redis]",
            ),
        ] {
            let Err(error) = read(text) else {
                panic!("{table} is refused");
            };

            assert_eq!(
                error,
                format!(
                    "{}: {table} says what the daemon serves, which is not part of the daemon's \
                     own configuration: give it to muructl apply -f",
                    path.display()
                )
            );
        }

        // The node's own classes, limits and conditions stay.

        let kept = read("[condition.busy]\nwhen = \"queue_depth{app='shop'} > 5\"\n");
        assert!(kept.is_ok(), "{:?}", kept.err());
    }

    #[test]
    fn the_events_table_says_how_long_events_are_kept() {
        // Issue 1256: by age, capped by count, with defaults for both.

        let defaults = settings("").unwrap().events;
        assert_eq!(defaults, crate::store::EventRetention::default());
        assert_eq!(
            event_retention_layers(&defaults),
            [
                "node: [events] keep = 7d (default)",
                "node: [events] max_count = 100000 (default)"
            ]
        );

        let stated = settings("[events]\nkeep = '36h'\nmax_count = 500\n")
            .unwrap()
            .events;
        assert_eq!(stated.keep, Duration::from_secs(36 * 3600));
        assert_eq!(
            event_retention_layers(&stated),
            [
                "node: [events] keep = 36h (daemon configuration)",
                "node: [events] max_count = 500 (daemon configuration)"
            ]
        );
        assert_eq!(duration_text(Duration::from_millis(1500)), "1500ms");
        assert_eq!(duration_text(Duration::from_secs(90)), "90s");

        let refused = |text: &str| settings(text).unwrap_err();
        assert!(refused("[events]\nkeep = 'a week'\n").starts_with("[events] keep: "));
        assert!(refused("[events]\nkeep = '0s'\n").contains("more than nothing"));
        assert_eq!(
            refused("[events]\nmax_count = 0\n"),
            "[events] max_count must be at least 1"
        );
    }

    #[test]
    fn the_cache_is_pruned_only_when_the_file_says_so() {
        // Issue 1202.

        let unset = settings("").unwrap();
        assert_eq!(unset.prune_cache, (false, false));
        assert_eq!(
            prune_cache_layer(unset.prune_cache),
            "node: [daemon] prune_cache = false (default)"
        );

        let set = settings("[daemon]\nprune_cache = true\n").unwrap();
        assert_eq!(
            prune_cache_layer(set.prune_cache),
            "node: [daemon] prune_cache = true (daemon configuration)"
        );
    }

    #[test]
    fn the_rotation_keys_in_force_are_listed_with_where_each_comes_from() {
        // Issue 1260: an age alone leaves no limit by count.

        assert_eq!(
            settings("").unwrap().rotation_layers,
            [
                "node: [logs] rotate = built-in (default)",
                "node: [logs] size = none (default)",
                "node: [logs] every = daily (default)",
                "node: [logs] keep = 14 (default)",
                "node: [logs] max_age = none (default)",
                "node: [logs] compress = zstd (default)"
            ]
        );
        assert_eq!(
            settings("[logs]\nsize = '100MB'\nmax_age = '7d'\n")
                .unwrap()
                .rotation_layers[1..5],
            [
                "node: [logs] size = 100MB (daemon configuration)",
                "node: [logs] every = daily (default)",
                "node: [logs] keep = no limit (max_age is set)",
                "node: [logs] max_age = 7d (daemon configuration)"
            ]
        );
        assert_eq!(
            settings("[logs]\nrotate = 'external'\n")
                .unwrap()
                .rotation_layers,
            ["node: [logs] rotate = external (daemon configuration)"]
        );
        assert!(
            settings("[logs]\nrotate = 'external'\nkeep = 3\n")
                .unwrap_err()
                .contains("so keep cannot be set with it: remove it")
        );
    }

    #[test]
    fn an_empty_file_gives_the_defaults() {
        let settings = settings("").unwrap();
        assert_eq!(
            settings.listeners,
            vec![("127.0.0.1:9080".parse().unwrap(), false)]
        );
        assert_eq!(settings.limits.max_body_size, 10 * 1024 * 1024);
        assert_eq!(settings.access_log, muru_edge::access::Node::default());
        assert!(settings.sinks.is_empty());
        assert!(settings.secrets.is_empty());
        assert!(settings.metrics.is_none());
        assert_eq!(settings.client_rules.directory, PathBuf::from("/etc/muru"));
    }

    #[test]
    fn the_tables_are_read_and_checked() {
        let settings = settings(
            "[[listener]]\naddress = '0.0.0.0:80'\n[[listener]]\naddress = '0.0.0.0:443'\ntls = true\n\
             [limits]\nmax_body_size = '1MB'\nqueue_timeout = '2s'\n\
             [dashboard]\nlisten = '127.0.0.1:8090'\n",
        )
        .unwrap();
        assert_eq!(settings.listeners.len(), 2);
        assert!(settings.listeners[1].1);
        assert_eq!(settings.limits.max_body_size, 1024 * 1024);
        assert_eq!(settings.limits.queue_timeout.as_secs(), 2);
        assert_eq!(settings.dashboard, Some("127.0.0.1:8090".parse().unwrap()));

        // The dashboard has no actions to switch on (issue 547).

        assert!(muru_config::Document::parse("[dashboard]\nactions = true\n").is_err());
    }

    #[test]
    fn a_mapped_loopback_address_is_read_as_the_loopback_address() {
        // Issue 1334: the dashboard's address is loopback and so allowed,
        // and the listener is the IPv4 one every later test sees.

        let settings = settings(
            "[[listener]]\naddress = '[::ffff:127.0.0.1]:9080'\n\
             [metrics]\nlisten = '[::ffff:127.0.0.1]:9464'\n\
             [dashboard]\nlisten = '[::ffff:127.0.0.1]:8090'\n",
        )
        .unwrap();

        assert_eq!(
            settings.listeners,
            vec![("127.0.0.1:9080".parse().unwrap(), false)]
        );
        assert_eq!(settings.metrics, Some("127.0.0.1:9464".parse().unwrap()));
        assert_eq!(settings.dashboard, Some("127.0.0.1:8090".parse().unwrap()));

        assert_eq!(
            crate::local_names::listeners(crate::locations::Mode::User, true, &settings.listeners)
                .len(),
            1
        );
        assert_eq!(
            crate::urls::address_name(settings.listeners[0].0.tcp().unwrap()),
            "localhost"
        );
    }

    #[test]
    fn a_unix_listener_is_named_by_its_resolved_path() {
        // Section 4.2: a bare name is a socket in the directory `l` of
        // the runtime directory, and the resolved path names the
        // listener in every table the edge is sent.

        let settings = settings(
            "[[listener]]\naddress = '127.0.0.1:9080'\n\
             [[listener]]\naddress = 'unix:http.sock'\ngroup = 'www-data'\nmode = '0666'\n\
             h2c = ['unix']\n\
             [listener.limits]\nmax_connections = 50\n\
             [listener.proxy]\ntrusted = ['unix']\nheaders = ['x-forwarded-for']\n\
             [[listener]]\naddress = 'unix:/srv/sockets/api.sock'\n",
        )
        .unwrap();
        let named = "unix:/run/muru/l/http.sock";

        assert_eq!(
            settings
                .listeners
                .iter()
                .map(|(address, tls)| (address.to_string(), *tls))
                .collect::<Vec<_>>(),
            [
                ("127.0.0.1:9080".to_owned(), false),
                (named.to_owned(), false),
                ("unix:/srv/sockets/api.sock".to_owned(), false),
            ]
        );
        assert_eq!(
            settings.listener_sockets,
            [
                crate::listen::SocketFile {
                    group: Some("www-data".to_owned()),
                    mode: 0o666,
                    ..crate::listen::SocketFile::at("/run/muru/l/http.sock".into())
                },
                crate::listen::SocketFile::at("/srv/sockets/api.sock".into()),
            ]
        );
        assert_eq!(settings.listener_sockets[1].mode, 0o660);
        assert_eq!(settings.h2c[0].listener, named);
        assert_eq!(settings.listener_limits[0].listener, named);
        assert_eq!(settings.listener_proxies[0].listener, named);
    }

    #[test]
    fn a_listeners_keys_are_checked_against_its_kind() {
        let refused = |text: &str| settings(text).unwrap_err();

        // The keys of a socket's file are refused on a TCP listener, and
        // TLS on a Unix socket.

        for key in ["owner = 'muru'", "group = 'www-data'", "mode = '0660'"] {
            let error = refused(&format!("[[listener]]\naddress = '0.0.0.0:80'\n{key}\n"));
            assert!(error.contains("is for a Unix socket listener"), "{error}");
        }

        let error = refused("[[listener]]\naddress = 'unix:http.sock'\ntls = true\n");
        assert!(
            error.contains("tls is not for a Unix socket listener"),
            "{error}"
        );

        let error = refused("[[listener]]\naddress = 'unix:http.sock'\nmode = 'rw'\n");
        assert!(error.contains("is not a mode"), "{error}");

        // A relative path has no meaning of its own, and a name is
        // lower case and at most 29 characters.

        let error = refused("[[listener]]\naddress = 'unix:run/http.sock'\n");
        assert!(error.contains("is a relative path"), "{error}");

        let error = refused(&format!(
            "[[listener]]\naddress = 'unix:{}'\n",
            "a".repeat(30)
        ));
        assert!(error.contains("1 to 29 characters"), "{error}");

        // The path's length is checked when the file is read, with the
        // limit named.

        let error = refused(&format!(
            "[[listener]]\naddress = 'unix:/{}'\n",
            "s".repeat(muru_config::listen::PATH_LIMIT)
        ));
        assert!(
            error.contains(&format!("past the {}", muru_config::listen::PATH_LIMIT)),
            "{error}"
        );

        // The same socket twice is one listener.

        let error = refused(
            "[[listener]]\naddress = 'unix:http.sock'\n\
             [[listener]]\naddress = 'unix:/run/muru/l/http.sock'\n",
        );
        assert!(error.contains("is given twice"), "{error}");

        // `unix:` in a list of peers is nginx's spelling; here it is the
        // word.

        let error = refused(
            "[[listener]]\naddress = 'unix:http.sock'\n[listener.proxy]\ntrusted = ['unix:']\n",
        );
        assert!(error.contains("write \"unix\", with no colon"), "{error}");
    }

    #[test]
    fn a_tunnel_listener_is_a_socket_muru_makes_named_by_its_tunnel() {
        // Section 13.18: a listener with a tunnel table has no address;
        // its socket is NAME.sock in the directory `t`, its agent's
        // alone to connect to, and its limits are keyed by that socket.

        const STORE: &str = "[secrets.store.node]\nkind = 'file'\n";

        let read = settings(&format!(
            "[[listener]]\naddress = '127.0.0.1:9080'\n\
             [[listener]]\ntunnel = {{ token = {{ store = 'node', key = 'cf' }} }}\n\
             [listener.limits]\nkeep_alive_timeout_proxy = '150s'\n\
             [[listener]]\n\
             [listener.tunnel]\nname = 'office'\ncommand = '/opt/bin/cloudflared'\n\
             args = ['--protocol', 'http2']\ntoken = {{ store = 'node', key = 'office' }}\n\
             {STORE}"
        ))
        .unwrap();

        let socket = PathBuf::from("/run/muru/t/cloudflared.sock");
        assert_eq!(read.listeners[1], (Address::Unix(socket.clone()), false));
        assert_eq!(
            read.listener_sockets,
            [
                crate::listen::SocketFile {
                    mode: 0o600,
                    ..crate::listen::SocketFile::at(socket.clone())
                },
                crate::listen::SocketFile {
                    mode: 0o600,
                    ..crate::listen::SocketFile::at("/run/muru/t/office.sock".into())
                },
            ]
        );
        assert_eq!(
            read.listener_limits[0].listener,
            "unix:/run/muru/t/cloudflared.sock"
        );
        assert_eq!(read.tunnels.len(), 2);
        assert_eq!(read.tunnels[0].name, "cloudflared");
        assert_eq!(read.tunnels[0].socket, socket);
        assert_eq!(read.tunnels[0].command, None);
        assert_eq!(read.tunnels[1].name, "office");
        assert_eq!(read.tunnels[1].args, ["--protocol", "http2"]);
        assert_eq!(read.tunnels[1].token.key, "office");

        // --listen serves that address alone, and no tunnel.

        let document = muru_config::Document::parse(&format!(
            "[[listener]]\ntunnel = {{ token = {{ store = 'node', key = 'cf' }} }}\n{STORE}"
        ))
        .unwrap();
        let overridden = NodeSettings::from_document(
            &document,
            Path::new("/etc/muru/muru.toml"),
            Path::new("/var/lib/muru/secrets"),
            Path::new("/run/muru"),
            &Overrides {
                listen: Some("127.0.0.1:9081".parse().unwrap()),
                ..Overrides::default()
            },
        )
        .unwrap();
        assert!(overridden.tunnels.is_empty());

        let refused = |text: &str| settings(&format!("{text}{STORE}")).unwrap_err();
        let token = "token = { store = 'node', key = 'cf' }";

        // An address and a tunnel are two listeners, not one.

        let error = refused(&format!(
            "[[listener]]\naddress = '127.0.0.1:9080'\ntunnel = {{ {token} }}\n"
        ));
        assert!(error.contains("has an address or a tunnel"), "{error}");

        let error = refused("[[listener]]\n");
        assert!(error.contains("or a tunnel table"), "{error}");

        // The socket, its one peer and what is trusted of it are Muru's.

        for key in [
            "mode = '0666'",
            "group = 'www-data'",
            "owner = 'muru'",
            "tls = true",
            "h2c = []",
            "proxy = {}",
        ] {
            let error = refused(&format!("[[listener]]\ntunnel = {{ {token} }}\n{key}\n"));
            assert!(error.contains("is not for a tunnel listener"), "{error}");
        }

        // A name is an instance's kind of name, and one of a kind.

        for name in ["Office", "9lives", "a.b", "unix:x", &"a".repeat(25)] {
            let error = refused(&format!(
                "[[listener]]\ntunnel = {{ name = '{name}', {token} }}\n"
            ));
            assert!(error.contains("is not a tunnel's name"), "{error}");
        }

        let error = refused(&format!(
            "[[listener]]\ntunnel = {{ {token} }}\n[[listener]]\ntunnel = {{ {token} }}\n"
        ));
        assert!(
            error.contains("listener tunnel cloudflared: the name is given twice"),
            "{error}"
        );

        // The token is in a declared store, and never a flag.

        let error = refused("[[listener]]\ntunnel = { token = { store = 'vault', key = 'cf' } }\n");
        assert!(
            error.contains("token store = \"vault\" names no store"),
            "{error}"
        );

        let error = refused(&format!(
            "[[listener]]\ntunnel = {{ {token}, args = ['--token', 'x'] }}\n"
        ));
        assert!(
            error.contains("listener tunnel cloudflared: args: \"--token\" sets --token"),
            "{error}"
        );

        let error = refused(&format!(
            "[[listener]]\ntunnel = {{ {token}, args = ['run'] }}\n"
        ));
        assert!(error.contains("is not a flag"), "{error}");

        // The directory of the tunnels' sockets is no listener's.

        let error = refused("[[listener]]\naddress = 'unix:/run/muru/t/cloudflared.sock'\n");
        assert!(
            error.contains("keeps the sockets of tunnel listeners in"),
            "{error}"
        );
    }

    #[test]
    fn a_listener_has_limits_of_its_own_over_the_nodes() {
        let settings = settings(
            "[[listener]]\naddress = '0.0.0.0:80'\n\
             [[listener]]\naddress = '10.0.0.1:8080'\n\
             [listener.limits]\nmax_connections = 100\nmax_connections_per_client = 0\n\
             keep_alive_timeout = '90s'\nmax_header_bytes = '16KB'\nhttp2 = { max_concurrent_streams = 32 }\n\
             [[listener]]\naddress = '0.0.0.0:443'\ntls = true\nlimits = {}\n\
             [limits]\nmax_connections = 5000\n",
        )
        .unwrap();
        assert_eq!(
            settings.listener_limits.len(),
            1,
            "an empty table says nothing"
        );
        let own = muru_edge::ListenerLimits::from_message(&settings.listener_limits[0]);
        assert_eq!(settings.listener_limits[0].listener, "10.0.0.1:8080");
        assert_eq!(own.max_connections, Some(100));
        assert_eq!(
            own.max_connections_per_client,
            Some(0),
            "0 turns the share off"
        );
        assert_eq!(own.max_requests_per_connection, None);

        let in_force = own.over(&settings.limits);
        assert_eq!(in_force.max_connections, 100);
        assert_eq!(in_force.max_connections_per_client, 0);
        assert_eq!(in_force.keep_alive_timeout.as_secs(), 90);
        assert_eq!(in_force.max_header_bytes, 16 * 1024);
        assert_eq!(in_force.http2_max_concurrent_streams, 32);
        assert_eq!(in_force.max_headers, settings.limits.max_headers);
        assert_eq!(in_force.max_body_size, settings.limits.max_body_size);
        assert_eq!(settings.limits.max_connections, 5000);

        let refused = |table: &str| {
            super::tests::settings(&format!(
                "[[listener]]\naddress = '0.0.0.0:80'\n[listener.limits]\n{table}\n"
            ))
            .unwrap_err()
        };
        assert_eq!(
            refused("max_connections = 0"),
            "listener 0.0.0.0:80: limits.max_connections must be at least 1"
        );
        assert!(
            refused("keep_alive_timeout = 'long'")
                .starts_with("listener 0.0.0.0:80: limits.keep_alive_timeout:")
        );
        assert!(
            refused("http2 = { max_concurrent_streams = 0 }")
                .ends_with("limits.http2.max_concurrent_streams must be at least 1")
        );
        assert!(
            muru_config::Document::parse(
                "[[listener]]\naddress = '0.0.0.0:80'\n[listener.limits]\nmax_body_size = '1MB'\n"
            )
            .is_err(),
            "a limit on one request is not a listener's to set"
        );
    }

    #[test]
    fn a_listener_has_proxy_settings_of_its_own_in_place_of_the_nodes() {
        let settings = settings(
            "[proxy]\ntrusted = ['loopback']\n\
             [[listener]]\naddress = '0.0.0.0:80'\nproxy = {}\n\
             [[listener]]\naddress = '10.0.0.1:8080'\n\
             [listener.proxy]\ntrusted = ['10.0.0.0/8']\nheaders = ['x-forwarded-for']\nrecursive = false\n\
             [[listener]]\naddress = '0.0.0.0:443'\ntls = true\n",
        )
        .unwrap();
        assert_eq!(settings.listener_proxies.len(), 2);
        let public = &settings.listener_proxies[0];
        assert_eq!(public.listener, "0.0.0.0:80");
        assert!(
            public.proxy.as_ref().unwrap().trusted.is_empty(),
            "an empty table trusts nothing"
        );
        let internal = settings.listener_proxies[1].proxy.as_ref().unwrap();
        assert_eq!(internal.trusted, ["10.0.0.0/8"]);
        assert_eq!(internal.headers, ["x-forwarded-for"]);
        assert!(!internal.recursive);
        assert_eq!(settings.proxy.as_ref().unwrap().trusted, ["loopback"]);

        let error = super::tests::settings(
            "[[listener]]\naddress = '0.0.0.0:80'\nproxy = { trusted = ['not an address'] }\n",
        )
        .unwrap_err();
        assert!(error.starts_with("listener 0.0.0.0:80: proxy:"), "{error}");
    }

    #[test]
    fn the_logs_table_says_which_records_the_access_log_writes() {
        let settings = settings(
            "[logs]\naccess_log = ['errors', 'slow:500ms']\naccess_log_exclude = ['path:/healthz']\n\
             access_log_format = 'combined'\naccess_log_query = 'mask'\n\
             [metrics]\nrequest_cpu = false\n",
        )
        .unwrap();
        assert_eq!(
            settings.access_log,
            muru_edge::access::Node {
                include: muru_edge::access::listed(
                    &["errors".to_owned(), "slow:500ms".to_owned()],
                    Reach::Operator,
                    PathOf::Client
                ),
                exclude: muru_edge::access::listed(
                    &["path:/healthz".to_owned()],
                    Reach::Operator,
                    PathOf::Client
                ),
                format: muru_edge::access::Format::Combined,
                query: muru_edge::access::Query::Mask,
                no_request_cpu: true,
            }
        );

        // The metrics table is read without a logs table too, and leaves
        // requests measured unless it says otherwise.

        let unmeasured = |text: &str| {
            let settings = super::tests::settings(text).unwrap();
            settings.access_log.no_request_cpu
        };
        assert!(unmeasured("[metrics]\nrequest_cpu = false\n"));
        assert!(!unmeasured("[metrics]\nlisten = '127.0.0.1:9464'\n"));
        assert_eq!(
            super::tests::settings("[logs]\naccess_log_format = 'common'\n").unwrap_err(),
            "[logs] access_log_format = \"common\" is not json or combined"
        );
        assert_eq!(
            super::tests::settings("[logs]\naccess_log_query = 'hide'\n").unwrap_err(),
            "[logs] access_log_query = \"hide\" is not keep, mask or drop"
        );
    }

    #[test]
    fn overrides_win_over_the_file() {
        let document = muru_config::Document::parse(
            "[[listener]]\naddress = '0.0.0.0:80'\n[daemon]\nuser = 'web'\n",
        )
        .unwrap();
        let settings = NodeSettings::from_document(
            &document,
            Path::new("muru.toml"),
            Path::new("secrets"),
            Path::new("run"),
            &Overrides {
                listen: Some("127.0.0.1:9000".parse().unwrap()),
                user: Some("svc".to_owned()),
                ..Overrides::default()
            },
        )
        .unwrap();
        assert_eq!(
            settings.listeners,
            vec![("127.0.0.1:9000".parse().unwrap(), false)]
        );
        assert_eq!(settings.service_user.as_deref(), Some("svc"));
    }

    #[test]
    fn mistakes_are_refused_by_table() {
        let refused = |text: &str| settings(text).unwrap_err();
        assert!(refused("[[listener]]\naddress = 'eighty'\n").contains("listener address"));
        assert!(refused("[limits]\nmax_connections = 0\n").contains("[limits] max_connections"));
        assert!(
            refused("[logs]\naccess_log = ['Some']\n")
                .contains("[logs] access_log: \"Some\" is not a request filter's name")
        );
        assert!(
            refused("[logs]\naccess_log_exclude = ['slow:soon']\n")
                .contains("[logs] access_log_exclude: slow:soon")
        );
        assert!(refused("[dashboard]\nlisten = '0.0.0.0:8090'\n").contains("loopback"));
        assert!(
            refused("[[listener]]\naddress = '0.0.0.0:443'\ntls = true\nh2c = ['loopback']\n")
                .contains("h2c is for a listener without TLS")
        );
        assert!(
            refused(
                "[[events.sink]]\nname = 'ops'\nurl = 'http://127.0.0.1:1/'\nsecret = 'x'\n\
                 [[events.sink]]\nname = 'ops'\nurl = 'http://127.0.0.1:2/'\nsecret = 'x'\n"
            )
            .contains("two sinks are named ops")
        );
        assert!(refused("[proxy]\ntrusted = ['not an address']\n").starts_with("[proxy]"));

        // A zero or an empty list would stand for the default in the
        // snapshot, so it is refused rather than quietly replaced.

        assert!(refused("[compression]\nmin_size = '0'\n").contains("at least 1 byte"));
        assert!(refused("[compression]\nencodings = []\n").contains("enabled = false"));
        assert!(refused("[compression]\ntypes = []\n").contains("enabled = false"));
    }
}
