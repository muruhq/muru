//! A tunnel agent as a supervised process (design specification
//! sections 13.17 and 13.18, issues 1322 and 481): `cloudflared`, which
//! connects out to Cloudflare and carries requests back to an address
//! the edge listens on.
//!
//! This module owns what every user of a tunnel needs: finding the
//! binary, building its command line, supervising the process on the
//! shared supervisor, readiness through the agent's `/ready` endpoint
//! and, for a quick tunnel, the public hostname through `/quicktunnel`.
//! Both are on the agent's metrics server, on a loopback port chosen
//! here; the agent's log lines are never parsed.
//!
//! A named tunnel is given by its token, which the agent takes from its
//! environment and nothing writes to disk. The token is asked of where
//! it is kept at every start of the agent, one after an exit included,
//! so an agent started again has the token as it is then (issue 1340).
//! Its agent can run under a log relay with a record of it kept by its
//! user, so that the next daemon takes the agent over and goes on asking
//! whether it is ready.
//!
//! When the tunnel starts relative to what it serves is its user's
//! choice. A development run starts it before its workers, which need
//! its address, behind a gate that makes that safe; a daemon and a
//! `muructl serve` process start it once they can answer its requests.

use std::collections::VecDeque;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::time::Instant;

use crate::supervisor::{
    Change, EventNames, InstanceSpec, RestartPolicy, Sink, Spec, StartEnv, StartEnvError,
    State as InstanceState, Supervisor,
};

/// How long a tunnel has from its start to be ready and, a quick tunnel,
/// to have its hostname.
pub const READY_WITHIN: Duration = Duration::from_secs(30);

/// The program a tunnel runs when its settings name none.
pub const DEFAULT_COMMAND: &str = "cloudflared";

/// How many of the agent's last lines are kept, for a start that fails.
const KEPT_LINES: usize = 20;

/// How long one request to the agent's metrics server may take.
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// How often a tunnel that is not up yet is asked whether it is.
const POLL_INTERVAL: Duration = Duration::from_millis(200);

/// How often a tunnel that is up is asked whether it still is.
const RECHECK_INTERVAL: Duration = Duration::from_secs(5);

/// The most of an answer from the metrics server that is read.
const MOST_ANSWER: u64 = 64 * 1024;

/// The event types a tunnel's process reports under.
const EVENTS: EventNames = EventNames {
    exited: "tunnel.exited",
    started: "tunnel.started",
    failed: "tunnel.failed",
    crash_looping: "tunnel.crash_looping",
    gave_up: "tunnel.gave_up",
    stopped: "tunnel.stopped",
    killed: "tunnel.killed",
    daemonized: "tunnel.daemonized",
};

/// The event of a tunnel that is ready, with its address when it has one.
pub const UP_EVENT: &str = "tunnel.up";

/// The event of a tunnel that was up and no longer answers as ready.
pub const DOWN_EVENT: &str = "tunnel.down";

/// The variable cloudflared reads a tunnel's token from.
pub const TOKEN_VARIABLE: &str = "TUNNEL_TOKEN";

/// A named tunnel's token, which is shown nowhere.
#[derive(Clone, PartialEq, Eq)]
pub struct Token(String);

impl Token {
    /// A token as its store, variable or file gives it, without the
    /// space around it. An empty one is refused.
    pub fn new(text: &str) -> Result<Self, String> {
        let text = text.trim();

        if text.is_empty() {
            return Err("the tunnel's token is empty".to_owned());
        }

        Ok(Self(text.to_owned()))
    }
}

impl std::fmt::Debug for Token {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Token(*****)")
    }
}

/// Where a named tunnel's token is kept, asked at every start of the
/// agent: a secret store, a file or a variable, as the tunnel's user
/// has it. Its error is why there is no token, and never has a value.
#[derive(Clone)]
pub struct TokenSource(Arc<TokenFn>);

/// What a `TokenSource` asks.
type TokenFn = dyn Fn() -> futures::future::BoxFuture<'static, Result<Token, String>> + Send + Sync;

impl TokenSource {
    /// A source that asks `resolve` each time.
    pub fn new<Asked, Answer>(resolve: Asked) -> Self
    where
        Asked: Fn() -> Answer + Send + Sync + 'static,
        Answer: Future<Output = Result<Token, String>> + Send + 'static,
    {
        Self(Arc::new(move || Box::pin(resolve())))
    }

    /// A source that gives the same token each time.
    pub fn fixed(token: Token) -> Self {
        Self::new(move || std::future::ready(Ok(token.clone())))
    }

    /// The token as it is now.
    pub async fn resolve(&self) -> Result<Token, String> {
        (self.0)().await
    }
}

impl std::fmt::Debug for TokenSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("TokenSource(*****)")
    }
}

/// What the tunnel is and where it carries requests to.
#[derive(Debug, Clone)]
pub enum Origin {
    /// A quick tunnel: a random public name for as long as the agent
    /// runs, with no account, to the HTTP address `url`.
    Quick {
        /// The address the agent sends requests to, as `http://IP:PORT`.
        url: String,
    },
    /// A named tunnel, by its token (section 13.18). Its hostnames and
    /// the service each is sent to are set at Cloudflare, so the agent
    /// is told no origin: `--url` would not replace them. The token is
    /// asked of its source at every start of the agent.
    Token(TokenSource),
}

/// How a tunnel's agent runs under a log relay (ADR 0059), which
/// outlives a daemon so that the next one takes the agent over.
#[derive(Clone)]
pub struct Relay {
    /// The executable to run `relay run` from: this program.
    pub executable: PathBuf,
    /// Where the relay's control socket and its record go.
    pub dirs: crate::locations::HostDirs,
    /// What the relay queues and does when full.
    pub settings: crate::host::RelaySettings,
    /// What the relay's process title names it for.
    pub title: String,
    /// Hears what the relay reports.
    pub watcher: crate::host::RelayWatcher,
}

impl std::fmt::Debug for Relay {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Relay")
            .field("dirs", &self.dirs)
            .field("title", &self.title)
            .finish_non_exhaustive()
    }
}

/// What a tunnel is started with.
#[derive(Debug, Clone)]
pub struct Setting {
    /// The agent's program: a name found on `PATH`, or a path. None is
    /// `cloudflared`.
    pub command: Option<String>,
    /// Arguments passed to the agent as given, after Muru's own.
    pub args: Vec<String>,
    /// What the tunnel carries requests to.
    pub origin: Origin,
    /// How long the agent gives its requests in flight when it is asked
    /// to stop, fitted to its user's shutdown budget.
    pub grace: Duration,
    /// The directory the agent runs in, and a relative `command` with a
    /// directory in it is taken from.
    pub cwd: PathBuf,
    /// The agent's whole environment.
    pub env: Vec<(String, String)>,
    /// Takes each line the agent writes, beside the last few kept here.
    /// An agent under a relay writes its lines to `log` and none here.
    pub sink: Option<Sink>,
    /// Whom the agent runs as, when not as this process.
    pub identity: Option<crate::host::Identity>,
    /// The agent's log relay, with which the agent outlives this
    /// process; none starts the agent directly.
    pub relay: Option<Relay>,
    /// The file the agent's lines go to through its relay; not used
    /// without one.
    pub log: PathBuf,
    /// Quick exits in a row after which the agent is left failed; none
    /// never gives up.
    pub give_up_after: Option<u32>,
    /// Which of a tunnel's agents this is, 0 unless another runs beside
    /// it: the number its relay's files and its lines' tags have, so
    /// that an agent started to take over from one that still runs, in
    /// the same directories, is given another.
    pub slot: u32,
}

/// A tunnel as recorded for the next daemon (section 13.18): its
/// agent's process, and the address of the agent's metrics server,
/// which was chosen when the agent started. It holds nothing of the
/// agent's environment.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Record {
    /// The address of the agent's metrics server.
    pub metrics: SocketAddr,
    /// How often the agent was started again after an exit.
    #[serde(default)]
    pub restarts: u64,
    /// The agent's process, as its supervisor records it.
    pub agent: crate::supervisor::Record,
}

/// Where a tunnel stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Its first agent has started and is not ready yet.
    Starting,
    /// The agent is connected and, a quick tunnel, has its hostname.
    Up,
    /// The agent exited or lost its connection after the tunnel was up,
    /// and the tunnel is coming back.
    Restarting,
    /// The agent kept exiting and is no longer started, or could not be
    /// started after an exit, its token no longer to be had above all,
    /// and is tried again.
    Failed,
}

impl State {
    /// The state as status and the dashboard name it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Up => "up",
            Self::Restarting => "restarting",
            Self::Failed => "failed",
        }
    }
}

/// Something that happened to a tunnel, for its user to say and record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// The event type.
    pub kind: &'static str,
    /// Its level.
    pub level: &'static str,
    /// What happened.
    pub message: String,
    /// For a tunnel that is up, its hostname when it has one, and
    /// whether that is another than it had before.
    pub up: Option<Up>,
}

/// What a tunnel that came up has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Up {
    /// The public hostname, for a quick tunnel.
    pub hostname: Option<String>,
    /// Whether the hostname is another than the tunnel last had.
    pub renamed: bool,
}

/// A tunnel as status gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// Where it stands.
    pub state: State,
    /// Its public hostname, while it has one.
    pub hostname: Option<String>,
    /// The agent's process, while it has one.
    pub pid: Option<u32>,
    /// How often the agent was started again after an exit.
    pub restarts: u64,
    /// Why the agent could not be started again after an exit, until a
    /// start succeeds.
    pub failure: Option<String>,
}

/// Why a tunnel could not be started, with the agent's last lines.
#[derive(Debug)]
pub struct StartError {
    /// What went wrong.
    pub reason: String,
    /// The last lines the agent wrote.
    pub lines: Vec<String>,
    /// Whether the token could not be had, so that no agent was run and
    /// there are no lines of one to speak of.
    pub no_token: bool,
}

impl std::error::Error for StartError {}

impl std::fmt::Display for StartError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.reason)?;

        if self.no_token {
            return Ok(());
        }

        formatter.write_str(&last_lines(&self.lines))
    }
}

/// The agent's last lines as an error shows them.
fn last_lines(lines: &[String]) -> String {
    if lines.is_empty() {
        return "; it wrote nothing".to_owned();
    }

    let mut text = "; its last lines:".to_owned();

    for line in lines {
        text.push_str("\n  ");
        text.push_str(line);
    }

    if let Some(meaning) = explain(lines) {
        text.push('\n');
        text.push_str(meaning);
    }

    text
}

/// What the agent's last lines mean, where they name a failure a reader
/// would have to look up: cloudflared's `quick tunnel provisioning
/// failed with status 429` is trycloudflare's limit on making quick
/// tunnels from one address in a short time.
pub fn explain(lines: &[String]) -> Option<&'static str> {
    lines
        .iter()
        .any(|line| line.contains("provisioning failed") && line.contains("429"))
        .then_some(
            "Cloudflare is limiting new quick tunnels from this address: wait a few minutes \
             and try again",
        )
}

/// Find the agent's program: `command` as a path when it has a directory
/// in it, relative to `cwd`, or else a name looked for in the
/// directories of `path`, which is the `PATH` variable's value.
pub fn find(
    command: Option<&str>,
    cwd: &Path,
    path: Option<&std::ffi::OsStr>,
) -> Result<PathBuf, String> {
    let command = command.unwrap_or(DEFAULT_COMMAND);

    if command.trim().is_empty() {
        return Err("the tunnel's command is empty".to_owned());
    }

    let given = Path::new(command);

    if given.components().count() > 1 {
        let program = cwd.join(given);

        return if is_executable(&program) {
            Ok(program)
        } else {
            Err(format!(
                "the tunnel's command {} is not an executable file",
                program.display()
            ))
        };
    }

    path.into_iter()
        .flat_map(std::env::split_paths)
        .map(|directory| directory.join(given))
        .find(|candidate| is_executable(candidate))
        .ok_or_else(|| {
            format!(
                "{command} is not on PATH: a tunnel runs Cloudflare's cloudflared, which is \
                 installed separately; the tunnel settings' command names it elsewhere"
            )
        })
}

/// Whether a path is a file this process may execute.
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;

    std::fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

/// The configuration file the agent is given: one that holds nothing.
/// Without `--config`, cloudflared reads `config.yml` from the home
/// directory's `.cloudflared` and other default places, and an `ingress`
/// list there replaces `--url` (issue 1335). A file that can hold
/// nothing fails loudly, and not open, should a cloudflared refuse it.
const NO_CONFIG: &str = "/dev/null";

/// What cloudflared says of `NO_CONFIG` as it starts, at the level of an
/// error though it is none. The line is not kept or passed on, so a
/// start that fails for another reason does not show it as a cause.
const NO_CONFIG_LINE: &str = "Configuration file /dev/null was empty";

/// An environment without the variables cloudflared reads the flags
/// that are Muru's from (issue 1335): `TUNNEL_HELLO_WORLD=true` or
/// `TUNNEL_BASTION=true` inherited from a shell would replace the
/// origin as the flag would. Variables of other flags stay, as those
/// flags may be given in `args`.
pub fn environment(env: Vec<(String, String)>) -> Vec<(String, String)> {
    env.into_iter()
        .filter(|(name, _)| {
            !muru_config::TUNNEL_FLAGS_OWNED
                .iter()
                .any(|owned| owned.variable == Some(name.as_str()))
        })
        .collect()
}

/// The agent's command line: Muru's own arguments, then `args` as given,
/// so an argument given can add to what Muru set. It cannot replace it:
/// the flags that are Muru's are `muru_config::TUNNEL_FLAGS_OWNED`, the
/// one list of them, and `Tunnel::start` refuses `args` that give one,
/// as the settings' own check does when they are read.
///
/// A named tunnel is run with `run`, the last word, after every flag:
/// `args` holds flags and their values alone, so none of it is taken
/// for the command. Its token is never here, where every user of the
/// machine could read it: the agent has it in its environment.
pub fn command_line(
    program: &Path,
    origin: &Origin,
    metrics: SocketAddr,
    grace: Duration,
    args: &[String],
) -> Vec<String> {
    let mut line = vec![
        program.display().to_string(),
        "tunnel".to_owned(),
        "--no-autoupdate".to_owned(),
        "--metrics".to_owned(),
        metrics.to_string(),
        "--grace-period".to_owned(),
        format!("{}s", grace.as_secs().max(1)),
        "--config".to_owned(),
        NO_CONFIG.to_owned(),
    ];

    if let Origin::Quick { url } = origin {
        line.push("--url".to_owned());
        line.push(url.clone());
    }

    line.extend(args.iter().cloned());

    if let Origin::Token(_) = origin {
        line.push("run".to_owned());
    }

    line
}

/// What a start of a named tunnel's agent has over the environment it
/// was given: its token, as its source has it when the agent is
/// started. The supervisor sets it over the environment `environment`
/// took the variables of Muru's flags out of, here and nowhere else, so
/// that no inherited `TUNNEL_TOKEN` is ever the one used, and it is in
/// no record. A quick tunnel has nothing to add.
fn start_environment(origin: &Origin) -> Option<StartEnv> {
    let Origin::Token(source) = origin else {
        return None;
    };

    let source = source.clone();

    Some(StartEnv(Arc::new(move || {
        let source = source.clone();

        Box::pin(async move {
            let token = source.resolve().await?;
            Ok(vec![(TOKEN_VARIABLE.to_owned(), token.0)])
        })
    })))
}

/// A loopback port nothing listens on now, for the agent's metrics
/// server: bound here to find it, and closed for the agent to bind.
fn free_port() -> std::io::Result<SocketAddr> {
    std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()
}

/// Ask the metrics server for a path: the status and the body, or
/// nothing when it does not answer in time.
async fn get(metrics: SocketAddr, path: &str) -> Option<(u16, String)> {
    let asked = async {
        let mut stream = tokio::net::TcpStream::connect(metrics).await.ok()?;
        let request = format!("GET {path} HTTP/1.0\r\nHost: {metrics}\r\n\r\n");
        stream.write_all(request.as_bytes()).await.ok()?;

        let mut answer = Vec::new();
        stream
            .take(MOST_ANSWER)
            .read_to_end(&mut answer)
            .await
            .ok()?;

        let answer = String::from_utf8_lossy(&answer);
        let (head, body) = answer.split_once("\r\n\r\n")?;
        let status = head.split_whitespace().nth(1)?.parse().ok()?;
        Some((status, body.to_owned()))
    };

    tokio::time::timeout(PROBE_TIMEOUT, asked)
        .await
        .ok()
        .flatten()
}

/// Whether the agent says it is connected: its `/ready` answers 200.
async fn ready(metrics: SocketAddr) -> bool {
    matches!(get(metrics, "/ready").await, Some((200, _)))
}

/// A quick tunnel's hostname, from the body `/quicktunnel` answers with,
/// when it names one that can stand in a URL.
fn hostname_in(body: &str) -> Option<String> {
    let answer: serde_json::Value = serde_json::from_str(body).ok()?;
    let hostname = answer
        .get("hostname")?
        .as_str()?
        .trim()
        .to_ascii_lowercase();

    let sound = !hostname.is_empty()
        && hostname.len() <= 253
        && !hostname.starts_with(['.', '-'])
        && hostname
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'.' || byte == b'-');

    sound.then_some(hostname)
}

/// A quick tunnel's hostname, once the agent has one.
async fn quick_hostname(metrics: SocketAddr) -> Option<String> {
    match get(metrics, "/quicktunnel").await {
        Some((200, body)) => hostname_in(&body),
        _ => None,
    }
}

/// The agent's last lines.
type Lines = Arc<Mutex<VecDeque<String>>>;

/// What a tunnel's supervisor is made from, the same for an agent that
/// is started and one that is taken over.
struct Built {
    program: PathBuf,
    spec: Spec,
    policy: RestartPolicy,
    instance: InstanceSpec,
    lines: Lines,
    dropped: Arc<std::sync::atomic::AtomicU64>,
}

impl Built {
    /// Find the agent's program and build its command line for the
    /// metrics address, its environment and how it is supervised.
    fn of(setting: &Setting, metrics: SocketAddr) -> Result<Self, String> {
        let path = setting
            .env
            .iter()
            .find(|(name, _)| name == "PATH")
            .map(|(_, value)| std::ffi::OsString::from(value));
        let program = find(setting.command.as_deref(), &setting.cwd, path.as_deref())?;

        // The settings were checked when they were read. A caller that
        // built its arguments another way is held to the same rule
        // (issue 1333).

        muru_config::check_tunnel_args(&setting.args)
            .map_err(|error| format!("the tunnel's args: {error}"))?;

        let lines: Lines = Arc::default();
        let kept = Arc::clone(&lines);
        let passed_on = setting.sink.clone();
        let sink = Sink(Arc::new(move |index, stderr, line: String| {
            if line.contains(NO_CONFIG_LINE) {
                return;
            }

            {
                let mut kept = kept.lock().expect("tunnel lines poisoned");
                kept.push_back(line.clone());

                while kept.len() > KEPT_LINES {
                    kept.pop_front();
                }
            }

            if let Some(sink) = &passed_on {
                (sink.0)(index, stderr, line);
            }
        }));

        let dropped = Arc::new(std::sync::atomic::AtomicU64::new(0));

        let spec = Spec {
            cwd: setting.cwd.clone(),
            env: environment(setting.env.clone()),
            identity: setting.identity,
            log: setting.log.clone(),
            relay: setting
                .relay
                .clone()
                .map(|relay| crate::supervisor::RelaySpec {
                    executable: relay.executable,
                    dirs: relay.dirs,
                    settings: relay.settings,
                    release: relay.title,
                    kind: "tunnel",
                    watcher: relay.watcher,
                    dropped: Arc::clone(&dropped),
                }),
            sink: Some(sink),
            stop_signal: libc::SIGTERM,
            stop_group: false,
            events: EVENTS,
            start_env: start_environment(&setting.origin),
            first_index: setting.slot,
        };

        // The agent is started again whenever it exits, for as long as
        // its user lasts, unless its user has it given up on: a tunnel
        // that was up is otherwise never given up on.

        let policy = RestartPolicy {
            give_up_after: setting.give_up_after,
            ..RestartPolicy::default()
        };

        let instance = InstanceSpec {
            command: command_line(
                &program,
                &setting.origin,
                metrics,
                setting.grace,
                &setting.args,
            ),
            env: Vec::new(),
            stale: Vec::new(),
        };

        Ok(Self {
            program,
            spec,
            policy,
            instance,
            lines,
            dropped,
        })
    }
}

/// Stop an agent that runs under a relay in `setting`'s directories as
/// the agent of `slot` and that no tunnel's record names: one a daemon
/// started to take over from another and did not live to record or to
/// stop. Gives its pid when there was one.
pub fn stop_unrecorded(setting: &Setting, slot: u32) -> Option<u32> {
    let relay = setting.relay.clone()?;

    crate::supervisor::stop_unrecorded(
        &crate::supervisor::RelaySpec {
            executable: relay.executable,
            dirs: relay.dirs,
            settings: relay.settings,
            release: relay.title,
            kind: "tunnel",
            watcher: relay.watcher,
            dropped: Arc::default(),
        },
        slot,
    )
}

/// A tunnel: its agent under the supervisor, and what it last said of
/// itself.
pub struct Tunnel {
    supervisor: Supervisor,
    metrics: SocketAddr,
    quick: bool,
    /// Lines the agent's relay dropped, which nothing here reports.
    _dropped: Arc<std::sync::atomic::AtomicU64>,
    lines: Lines,
    state: State,
    hostname: Option<String>,
    /// The hostname the tunnel last had while up, which outlasts a
    /// restart so that a new one is seen to be new.
    last_hostname: Option<String>,
    restarts: u64,
    /// Why the agent could not be started again, as last said.
    failure: Option<String>,
    asked_at: Instant,
}

impl Tunnel {
    /// Start the agent. The tunnel is not up yet: `wait_up` waits for
    /// it, or `check` says when it is. A program that cannot be found
    /// or started is an error that says so, and so is a named tunnel's
    /// token that its source does not have.
    pub async fn start(setting: Setting) -> Result<Self, StartError> {
        let failed = |reason: String| StartError {
            reason,
            lines: Vec::new(),
            no_token: false,
        };

        let metrics = free_port()
            .map_err(|error| failed(format!("no loopback port for the tunnel: {error}")))?;
        let built = Built::of(&setting, metrics).map_err(failed)?;
        let program = built.program.clone();

        let supervisor = Supervisor::start(
            built.spec,
            built.policy,
            vec![built.instance],
            setting.grace,
        )
        .await
        .map_err(|error| match error.downcast::<StartEnvError>() {
            Ok(StartEnvError(reason)) => StartError {
                reason,
                lines: Vec::new(),
                no_token: true,
            },
            Err(error) => failed(format!(
                "{} could not be started: {error:#}",
                program.display()
            )),
        })?;

        Ok(Self {
            supervisor,
            metrics,
            quick: matches!(setting.origin, Origin::Quick { .. }),
            _dropped: built.dropped,
            lines: built.lines,
            state: State::Starting,
            hostname: None,
            last_hostname: None,
            restarts: 0,
            failure: None,
            asked_at: Instant::now(),
        })
    }

    /// Take over the agent a previous daemon recorded (section 13.18),
    /// which runs under its relay: an agent that is still there is left
    /// as it is and asked whether it is ready at its recorded metrics
    /// address, and one that ended while no daemon looked is started
    /// again after the wait its exits call for. A tunnel whose agent was
    /// there is taken as up, as it was under the daemon before, until
    /// the agent says otherwise.
    pub fn adopt(setting: Setting, record: &Record) -> Result<Self, StartError> {
        let failed = |reason: String| StartError {
            reason,
            lines: Vec::new(),
            no_token: false,
        };

        let built = Built::of(&setting, record.metrics).map_err(failed)?;
        let supervisor = Supervisor::adopt(
            built.spec,
            built.policy,
            vec![built.instance],
            &record.agent,
        )
        .map_err(|error| failed(format!("the tunnel's agent was not taken over: {error:#}")))?;

        let kept = supervisor
            .instances()
            .next()
            .is_some_and(|instance| instance.state() == InstanceState::Running);

        // An agent that was kept is asked at the first check.

        let asked_at = Instant::now()
            .checked_sub(RECHECK_INTERVAL)
            .unwrap_or_else(Instant::now);

        Ok(Self {
            supervisor,
            metrics: record.metrics,
            quick: matches!(setting.origin, Origin::Quick { .. }),
            _dropped: built.dropped,
            lines: built.lines,
            state: if kept { State::Up } else { State::Restarting },
            hostname: None,
            last_hostname: None,
            restarts: record.restarts,
            failure: None,
            asked_at,
        })
    }

    /// The tunnel as a record for the next daemon.
    pub fn record(&self) -> Record {
        Record {
            metrics: self.metrics,
            restarts: self.restarts,
            agent: self.supervisor.record(),
        }
    }

    /// What adoption found of the agent; none for a tunnel this process
    /// started.
    pub fn adopted(&self) -> Option<&crate::supervisor::Adopted> {
        self.supervisor.adopted().first()
    }

    /// Wait for the tunnel to be up for the first time: the agent ready
    /// and, a quick tunnel, its hostname known. An agent that exits
    /// first, or is not up within `within`, is an error with its last
    /// lines; the caller stops the tunnel.
    pub async fn wait_up(&mut self, within: Duration) -> Result<Option<String>, StartError> {
        let deadline = Instant::now() + within;

        loop {
            if let Some(hostname) = self.ask().await {
                self.came_up(hostname.clone());
                return Ok(hostname);
            }

            if let Ok(Some(exit)) = self.supervisor.try_exited(0) {
                return Err(
                    self.start_error(format!("the tunnel's agent {exit} before it was ready"))
                );
            }

            if Instant::now() >= deadline {
                return Err(self.start_error(format!(
                    "the tunnel was not ready within {} seconds",
                    within.as_secs()
                )));
            }

            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    /// A start's failure, with the agent's last lines.
    fn start_error(&self, reason: String) -> StartError {
        StartError {
            reason,
            lines: self.last_lines(),
            no_token: false,
        }
    }

    /// Whether the tunnel is up now: nothing when it is not, and when it
    /// is, its hostname, which only a quick tunnel has.
    async fn ask(&mut self) -> Option<Option<String>> {
        self.asked_at = Instant::now();

        if !ready(self.metrics).await {
            return None;
        }

        if !self.quick {
            return Some(None);
        }

        quick_hostname(self.metrics).await.map(Some)
    }

    /// Take the tunnel as up with this hostname, saying whether the
    /// hostname is new.
    fn came_up(&mut self, hostname: Option<String>) -> Up {
        let renamed = self.last_hostname.is_some() && self.last_hostname != hostname;
        self.state = State::Up;
        self.hostname.clone_from(&hostname);
        self.last_hostname.clone_from(&hostname);
        Up { hostname, renamed }
    }

    /// Look at the tunnel, as its user does about once a second: reap an
    /// agent that exited, start one that is due, and ask the agent
    /// whether the tunnel is up, with what happened.
    pub async fn check(&mut self) -> Vec<Event> {
        let mut events = Vec::new();

        let named = format!("instance {} ", self.slot());

        for report in self.supervisor.check().await {
            let said = report
                .message
                .strip_prefix(&named)
                .unwrap_or(&report.message);

            match report.change {
                Change::Exited(_) => {
                    self.state = State::Restarting;
                    self.hostname = None;
                }
                Change::Started { again } => {
                    self.restarts += u64::from(again);
                    self.failure = None;

                    if self.state == State::Failed {
                        self.state = State::Restarting;
                    }
                }

                // A start that failed, the token no longer to be had
                // above all: the tunnel says so until one succeeds.
                Change::None if report.kind == EVENTS.failed => {
                    self.state = State::Failed;
                    self.hostname = None;
                    self.failure = Some(said.to_owned());
                }
                Change::None => {}
            }

            events.push(Event {
                kind: report.kind,
                level: report.level,
                message: format!("the tunnel's agent {said}"),
                up: None,
            });
        }

        let agent = self
            .supervisor
            .instances()
            .next()
            .map(crate::supervisor::Instance::state);
        let running = agent == Some(InstanceState::Running);

        // An agent that kept exiting and was given up on is not started
        // again, and its tunnel says so.

        if agent == Some(InstanceState::Failed) {
            self.state = State::Failed;
            self.hostname = None;
        }

        // A tunnel that is up is asked less often than one coming up.

        let every = match self.state {
            State::Up => RECHECK_INTERVAL,
            State::Starting | State::Restarting | State::Failed => POLL_INTERVAL,
        };

        if !running || self.asked_at.elapsed() < every {
            return events;
        }

        match (self.state, self.ask().await) {
            (State::Up, Some(hostname)) if hostname == self.hostname => {}
            (_, Some(hostname)) => {
                let up = self.came_up(hostname);
                events.push(Event {
                    kind: UP_EVENT,
                    level: "info",
                    message: match &up.hostname {
                        Some(hostname) => format!("the tunnel is up at https://{hostname}"),
                        None => "the tunnel is up".to_owned(),
                    },
                    up: Some(up),
                });
            }
            (State::Up, None) => {
                self.state = State::Restarting;
                self.hostname = None;
                events.push(Event {
                    kind: DOWN_EVENT,
                    level: "warning",
                    message: "the tunnel's agent no longer says it is connected".to_owned(),
                    up: None,
                });
            }
            (State::Starting | State::Restarting | State::Failed, None) => {}
        }

        events
    }

    /// The tunnel as status gives it.
    pub fn status(&self) -> Status {
        Status {
            state: self.state,
            hostname: self.hostname.clone(),
            pid: self
                .supervisor
                .instances()
                .next()
                .and_then(|instance| instance.pid()),
            restarts: self.restarts,
            failure: self.failure.clone(),
        }
    }

    /// Which of the tunnel's agents this is: the slot it was started
    /// with, or the one its record gave.
    pub fn slot(&self) -> u32 {
        self.supervisor
            .instances()
            .next()
            .map_or(0, crate::supervisor::Instance::index)
    }

    /// The last lines the agent wrote, the oldest first.
    pub fn last_lines(&self) -> Vec<String> {
        self.lines
            .lock()
            .expect("tunnel lines poisoned")
            .iter()
            .cloned()
            .collect()
    }

    /// Have the agent's relay open its log again by name, after the
    /// file was renamed.
    pub fn reopen_log(&self) -> Vec<tokio::sync::watch::Receiver<u64>> {
        self.supervisor.reopen()
    }

    /// The address of the agent's metrics server.
    pub fn metrics(&self) -> SocketAddr {
        self.metrics
    }

    /// Stop the agent and wait for it to exit: it is asked to with
    /// SIGTERM, on which it unregisters its connections at once,
    /// finishes its requests in flight and exits when they are done. It
    /// is killed when it is still there at `kill_at`.
    pub async fn stop(self, kill_at: Instant) {
        self.supervisor.stop_until(kill_at).await;
    }

    /// Kill the agent without waiting for it to go: for one started to
    /// take over from another that its user can no longer wait for.
    pub fn kill(self) {
        self.supervisor.kill_all();
    }

    /// Leave the agent running under its relay and forget it, for a
    /// daemon that detaches: its record, taken before, is what the next
    /// daemon takes it over by.
    pub fn release(self) {
        self.supervisor.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_line_is_muru_s_arguments_then_the_settings_own() {
        let line = command_line(
            Path::new("/opt/bin/cloudflared"),
            &Origin::Quick {
                url: "http://127.0.0.1:4001".to_owned(),
            },
            "127.0.0.1:4002".parse().unwrap(),
            Duration::from_secs(8),
            &["--protocol".to_owned(), "http2".to_owned()],
        );

        assert_eq!(
            line,
            [
                "/opt/bin/cloudflared",
                "tunnel",
                "--no-autoupdate",
                "--metrics",
                "127.0.0.1:4002",
                "--grace-period",
                "8s",
                "--config",
                "/dev/null",
                "--url",
                "http://127.0.0.1:4001",
                "--protocol",
                "http2",
            ]
        );
    }

    // Section 13.18: a named tunnel is run by its token, which is in the
    // agent's environment and never on its command line.

    #[tokio::test]
    async fn a_named_tunnel_is_run_with_no_origin_and_its_token_in_the_environment() {
        let origin = Origin::Token(TokenSource::fixed(Token::new(" eyJhIjoiYSJ9\n").unwrap()));
        let line = command_line(
            Path::new("/opt/bin/cloudflared"),
            &origin,
            "127.0.0.1:4002".parse().unwrap(),
            Duration::from_secs(30),
            &["--protocol".to_owned(), "http2".to_owned()],
        );

        assert_eq!(
            line,
            [
                "/opt/bin/cloudflared",
                "tunnel",
                "--no-autoupdate",
                "--metrics",
                "127.0.0.1:4002",
                "--grace-period",
                "30s",
                "--config",
                "/dev/null",
                "--protocol",
                "http2",
                "run",
            ]
        );

        // A token a shell held is not the agent's: the variables of
        // Muru's flags are taken out of what the agent is given, and the
        // token its source has is what a start sets over the rest.

        let pair = |name: &str, value: &str| (name.to_owned(), value.to_owned());
        let inherited = vec![
            pair("PATH", "/usr/bin"),
            pair("TUNNEL_TOKEN", "another"),
            pair("TUNNEL_URL", "http://127.0.0.1:9"),
            pair("TUNNEL_LOGLEVEL", "debug"),
        ];

        assert_eq!(
            environment(inherited),
            [pair("PATH", "/usr/bin"), pair("TUNNEL_LOGLEVEL", "debug")]
        );

        let at_start = start_environment(&origin).unwrap();
        assert_eq!(
            (at_start.0)().await,
            Ok(vec![pair("TUNNEL_TOKEN", "eyJhIjoiYSJ9")])
        );

        let quick = Origin::Quick {
            url: "http://127.0.0.1:4001".to_owned(),
        };
        assert!(start_environment(&quick).is_none());

        // The token is shown nowhere, and an empty one is no token.

        assert_eq!(format!("{origin:?}"), "Token(TokenSource(*****))");
        assert!(Token::new(" \n").is_err());
    }

    /// A stand-in agent that runs until it is told to stop, whatever
    /// its arguments.
    fn sleeper(directory: &Path) -> String {
        use std::os::unix::fs::PermissionsExt as _;

        let program = directory.join("agent");
        std::fs::write(&program, "#!/bin/sh\nexec sleep 60\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        program.display().to_string()
    }

    // Section 13.18: a tunnel's record is what the next daemon takes its
    // agent over by, and holds nothing of the agent's environment.

    #[tokio::test]
    async fn a_tunnel_s_agent_is_taken_over_by_its_record() {
        let directory = tempfile::tempdir().unwrap();

        let setting = Setting {
            command: Some(sleeper(directory.path())),
            args: Vec::new(),
            origin: Origin::Token(TokenSource::fixed(Token::new("a-secret-token").unwrap())),
            grace: Duration::from_secs(2),
            cwd: directory.path().to_path_buf(),
            env: Vec::new(),
            sink: None,
            identity: None,
            relay: None,
            log: PathBuf::new(),
            give_up_after: None,
            slot: 0,
        };

        let first = Tunnel::start(setting.clone()).await.unwrap();
        let pid = first.status().pid.unwrap();
        assert_eq!(first.status().state, State::Starting);
        assert!(first.adopted().is_none());

        let record = first.record();
        let written = toml::to_string(&record).unwrap();
        assert!(written.contains(&format!("metrics = \"{}\"", first.metrics())));
        assert!(!written.contains("a-secret-token") && !written.contains("TUNNEL_TOKEN"));

        // A daemon that detaches leaves the agent running, and the next
        // one has the same process and metrics address, taken as up.

        first.release();
        let record: Record = toml::from_str(&written).unwrap();
        let second = Tunnel::adopt(setting, &record).unwrap();

        assert_eq!(second.status().pid, Some(pid));
        assert_eq!(second.status().state, State::Up);
        assert_eq!(second.metrics(), record.metrics);
        assert_eq!(
            second.adopted(),
            Some(&crate::supervisor::Adopted::Kept(pid))
        );

        second.stop(Instant::now() + Duration::from_secs(5)).await;

        // An agent that was taken over is gone to its supervisor once
        // nothing can be read of it, which on macOS is a moment before
        // this process, whose child it still is, can reap it (issue
        // 1343).

        let deadline = Instant::now() + Duration::from_secs(5);

        while crate::host::alive(pid) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        assert!(!crate::host::alive(pid));
    }

    // Issue 1340: an agent started beside another has a slot of its
    // own, which its record carries to the daemon that takes it over.

    #[tokio::test]
    async fn an_agent_s_slot_is_in_its_record_and_kept_when_it_is_taken_over() {
        let directory = tempfile::tempdir().unwrap();

        let setting = |slot: u32| Setting {
            command: Some(sleeper(directory.path())),
            args: Vec::new(),
            origin: Origin::Token(TokenSource::fixed(Token::new("a-secret-token").unwrap())),
            grace: Duration::from_secs(2),
            cwd: directory.path().to_path_buf(),
            env: Vec::new(),
            sink: None,
            identity: None,
            relay: None,
            log: PathBuf::new(),
            give_up_after: None,
            slot,
        };

        let first = Tunnel::start(setting(1)).await.unwrap();
        assert_eq!(first.slot(), 1);

        let record = first.record();
        assert_eq!(record.agent.instances[0].index, 1);
        first.release();

        // The daemon that takes it over asks for no slot: the record's
        // is the agent's.

        let second = Tunnel::adopt(setting(0), &record).unwrap();
        assert_eq!(second.slot(), 1);
        second.stop(Instant::now() + Duration::from_secs(5)).await;
    }

    // Issue 1340: the token is asked of its source at every start of
    // the agent, so one started again after an exit has the token as it
    // is then, and a start with no token to be had fails and is tried
    // again.

    #[tokio::test]
    async fn an_agent_started_again_has_the_token_as_its_source_has_it_then() {
        use std::os::unix::fs::PermissionsExt as _;

        let directory = tempfile::tempdir().unwrap();
        let kept = directory.path().join("token");
        let given = directory.path().join("given");
        let program = directory.path().join("agent");
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$TUNNEL_TOKEN\" >> {}\nexec sleep 60\n",
                given.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();

        let source = {
            let kept = kept.clone();

            TokenSource::new(move || {
                let read = std::fs::read_to_string(&kept)
                    .map_err(|_| "the token is not in its store".to_owned())
                    .and_then(|text| Token::new(&text));
                std::future::ready(read)
            })
        };

        let setting = Setting {
            command: Some(program.display().to_string()),
            args: Vec::new(),
            origin: Origin::Token(source),
            grace: Duration::from_secs(2),
            cwd: directory.path().to_path_buf(),
            env: vec![
                ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
                (TOKEN_VARIABLE.to_owned(), "inherited".to_owned()),
            ],
            sink: None,
            identity: None,
            relay: None,
            log: PathBuf::new(),
            give_up_after: None,
            slot: 0,
        };

        // With no token to be had nothing is run, and the error is the
        // source's own.

        let refused = match Tunnel::start(setting.clone()).await {
            Ok(_) => panic!("the tunnel started"),
            Err(error) => error,
        };

        assert_eq!(refused.to_string(), "the token is not in its store");
        assert!(!given.exists());

        let tokens = || {
            std::fs::read_to_string(&given)
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };

        std::fs::write(&kept, "first\n").unwrap();
        let mut tunnel = Tunnel::start(setting).await.unwrap();
        let first = tunnel.status().pid.unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);

        while tokens().is_empty() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        assert_eq!(tokens(), ["first"]);

        // The token is no longer in its store when the agent exits: the
        // agent is not started again without one, which the tunnel says.

        std::fs::remove_file(&kept).unwrap();
        crate::host::signal_process(first, libc::SIGKILL);

        let mut events = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(30);

        while tunnel.status().failure.is_none() && Instant::now() < deadline {
            events.extend(tunnel.check().await);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let status = tunnel.status();
        assert_eq!((status.state, status.pid), (State::Failed, None));
        assert!(
            status.failure.as_deref().is_some_and(|failure| failure
                .starts_with("could not be started: the token is not in its store; ")),
            "{status:?}"
        );
        assert!(
            events.iter().any(|event| event.kind == "tunnel.failed"
                && event.message.starts_with(
                    "the tunnel's agent could not be started: the token is not in its store"
                )),
            "{events:?}"
        );

        // Once the store has a token again the next try starts the
        // agent, with that token and not the one it had before.

        std::fs::write(&kept, "second\n").unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);

        while tunnel.status().pid.is_none() && Instant::now() < deadline {
            tunnel.check().await;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let status = tunnel.status();
        assert!(status.pid.is_some_and(|pid| pid != first), "{status:?}");
        assert_eq!((status.state, status.failure), (State::Restarting, None));
        assert_eq!(status.restarts, 1);

        let deadline = Instant::now() + Duration::from_secs(10);

        while tokens().len() < 2 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        assert_eq!(tokens(), ["first", "second"]);

        // Nothing of either token is in the record.

        let written = toml::to_string(&tunnel.record()).unwrap();
        assert!(!written.contains("first") && !written.contains("second"));

        tunnel.stop(Instant::now() + Duration::from_secs(5)).await;
    }

    // Issue 1335: a variable that would set a flag of Muru's is not the
    // agent's, and one of a flag args may give is.

    #[test]
    fn the_agent_s_environment_has_no_variable_of_a_flag_that_is_muru_s() {
        let pair = |name: &str| (name.to_owned(), "x".to_owned());
        let kept = [
            "PATH",
            "HOME",
            "TUNNEL_LOGLEVEL",
            "TUNNEL_REGION",
            "MURU_TUNNEL_URL",
        ];
        let removed = [
            "NO_AUTOUPDATE",
            "TUNNEL_METRICS",
            "TUNNEL_GRACE_PERIOD",
            "TUNNEL_URL",
            "TUNNEL_UNIX_SOCKET",
            "TUNNEL_HELLO_WORLD",
            "TUNNEL_BASTION",
            "TUNNEL_NAME",
            "TUNNEL_TOKEN",
            "TUNNEL_TOKEN_FILE",
            "TUNNEL_CRED_FILE",
            "TUNNEL_CRED_CONTENTS",
        ];

        let env = kept.iter().chain(&removed).map(|name| pair(name)).collect();

        assert_eq!(
            environment(env),
            kept.iter().map(|name| pair(name)).collect::<Vec<_>>()
        );
    }

    // Issue 1333: a caller's arguments are checked as the settings' are,
    // before anything is started.

    #[tokio::test]
    async fn a_tunnel_does_not_start_with_an_argument_that_is_muru_s() {
        let setting = |args: &[&str]| Setting {
            command: Some("/bin/sh".to_owned()),
            args: args.iter().map(|&arg| arg.to_owned()).collect(),
            origin: Origin::Quick {
                url: "http://127.0.0.1:4001".to_owned(),
            },
            grace: Duration::from_secs(1),
            cwd: PathBuf::from("/"),
            env: Vec::new(),
            sink: None,
            identity: None,
            relay: None,
            log: PathBuf::new(),
            give_up_after: None,
            slot: 0,
        };

        let refused = match Tunnel::start(setting(&["--url=http://127.0.0.1:8000"])).await {
            Ok(_) => panic!("the tunnel started"),
            Err(error) => error,
        };

        assert_eq!(
            refused.reason,
            "the tunnel's args: \"--url=http://127.0.0.1:8000\" sets --url, which is Muru's \
             to set"
        );
    }

    #[test]
    fn the_program_is_found_on_path_or_taken_as_a_path() {
        use std::os::unix::fs::PermissionsExt as _;

        let directory = tempfile::tempdir().unwrap();
        let bin = directory.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let program = bin.join("cloudflared");
        std::fs::write(&program, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let plain = bin.join("notes");
        std::fs::write(&plain, "").unwrap();
        std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o644)).unwrap();

        let path = std::env::join_paths([Path::new("/nonexistent"), bin.as_path()]).unwrap();
        let cwd = directory.path();

        assert_eq!(find(None, cwd, Some(&path)), Ok(program.clone()));
        assert_eq!(find(Some("bin/cloudflared"), cwd, None), Ok(program));

        // A missing binary says what it is and how to name another.

        let missing = find(None, cwd, Some(std::ffi::OsStr::new("/nonexistent"))).unwrap_err();
        assert!(
            missing.starts_with("cloudflared is not on PATH"),
            "{missing}"
        );
        assert!(find(Some("notes"), cwd, Some(&path)).is_err());
        assert!(find(Some("bin/notes"), cwd, None).is_err());
        assert!(find(Some(" "), cwd, Some(&path)).is_err());
    }

    #[test]
    fn a_hostname_is_taken_only_when_it_can_stand_in_a_url() {
        assert_eq!(
            hostname_in(r#"{"hostname":"Calm-River-1234.trycloudflare.com"}"#).as_deref(),
            Some("calm-river-1234.trycloudflare.com")
        );
        assert_eq!(hostname_in(r#"{"hostname":""}"#), None);
        assert_eq!(hostname_in(r#"{"hostname":"a/b"}"#), None);
        assert_eq!(hostname_in(r#"{"hostname":"a b"}"#), None);
        assert_eq!(hostname_in(r#"{"hostname":".a"}"#), None);
        assert_eq!(hostname_in("not json"), None);
        assert_eq!(hostname_in(r#"{"name":"x"}"#), None);
    }

    #[tokio::test]
    async fn the_metrics_server_says_when_a_tunnel_is_ready_and_what_it_is_called() {
        // A stand-in for the agent's metrics server, whose /ready answers
        // 503 until the second time it is asked.

        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let metrics = listener.local_addr().unwrap();

        tokio::spawn(async move {
            let mut asked = 0;

            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = [0u8; 1024];
                let read = stream.read(&mut request).await.unwrap();
                let request = String::from_utf8_lossy(&request[..read]).into_owned();

                let (status, body) = if request.starts_with("GET /ready ") {
                    asked += 1;

                    match asked {
                        1 => ("503 Service Unavailable", r#"{"status":503}"#),
                        _ => ("200 OK", r#"{"status":200,"readyConnections":1}"#),
                    }
                } else if request.starts_with("GET /quicktunnel ") {
                    ("200 OK", r#"{"hostname":"calm-river.trycloudflare.com"}"#)
                } else {
                    ("404 Not Found", "")
                };

                let answer =
                    format!("HTTP/1.0 {status}\r\nContent-Type: application/json\r\n\r\n{body}");
                stream.write_all(answer.as_bytes()).await.unwrap();
            }
        });

        assert!(!ready(metrics).await);
        assert!(ready(metrics).await);
        assert_eq!(
            quick_hostname(metrics).await.as_deref(),
            Some("calm-river.trycloudflare.com")
        );
        assert_eq!(
            get(metrics, "/other").await.map(|(status, _)| status),
            Some(404)
        );

        // Nothing listening is not ready, and no error.

        let closed = free_port().unwrap();
        assert!(!ready(closed).await);
        assert_eq!(quick_hostname(closed).await, None);
    }

    #[test]
    fn a_start_s_failure_shows_the_agent_s_last_lines() {
        let error = StartError {
            reason: "the tunnel was not ready within 30 seconds".to_owned(),
            lines: vec!["ERR one".to_owned(), "ERR two".to_owned()],
            no_token: false,
        };

        assert_eq!(
            error.to_string(),
            "the tunnel was not ready within 30 seconds; its last lines:\n  ERR one\n  ERR two"
        );
        assert!(
            StartError {
                reason: "x".to_owned(),
                lines: Vec::new(),
                no_token: false,
            }
            .to_string()
            .ends_with("; it wrote nothing")
        );

        // A token that could not be had ran no agent to write anything.

        assert_eq!(
            StartError {
                reason: "secret node/token: not found".to_owned(),
                lines: Vec::new(),
                no_token: true,
            }
            .to_string(),
            "secret node/token: not found"
        );
    }

    // A failure cloudflared words tersely is said in plain words after
    // its lines.

    #[test]
    fn a_refusal_to_make_a_quick_tunnel_is_explained() {
        let refused = vec![
            "INF Requesting new quick Tunnel on trycloudflare.com...".to_owned(),
            "quick tunnel provisioning failed with status 429: [10000] Tunnelstore request failed"
                .to_owned(),
        ];
        let error = StartError {
            reason: "the tunnel's agent exited".to_owned(),
            lines: refused.clone(),
            no_token: false,
        };

        assert!(
            error.to_string().ends_with(
                "Tunnelstore request failed\nCloudflare is limiting new quick tunnels from \
                 this address: wait a few minutes and try again"
            ),
            "{error}"
        );
        assert!(explain(&refused).is_some());
        assert_eq!(explain(&["ERR one".to_owned()]), None);
    }
}
