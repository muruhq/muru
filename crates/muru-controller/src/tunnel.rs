//! A tunnel agent as a supervised process (design specification section
//! 13.17, issue 1322): `cloudflared`, which connects out to Cloudflare
//! and carries requests back to an address the edge listens on.
//!
//! This module owns what every user of a tunnel needs: finding the
//! binary, building its command line, supervising the process on the
//! shared supervisor, readiness through the agent's `/ready` endpoint
//! and, for a quick tunnel, the public hostname through `/quicktunnel`.
//! Both are on the agent's metrics server, on a loopback port chosen
//! here; the agent's log lines are never parsed.
//!
//! When the tunnel starts relative to what it serves is its user's
//! choice. A development run starts it before its workers, which need
//! its address, behind a gate that makes that safe.

use std::collections::VecDeque;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::time::Instant;

use crate::supervisor::{
    Change, EventNames, InstanceSpec, RestartPolicy, Sink, Spec, State as InstanceState, Supervisor,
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
    daemonised: "tunnel.daemonised",
};

/// The event of a tunnel that is ready, with its address when it has one.
pub const UP_EVENT: &str = "tunnel.up";

/// The event of a tunnel that was up and no longer answers as ready.
pub const DOWN_EVENT: &str = "tunnel.down";

/// What the tunnel carries requests to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// A quick tunnel: a random public name for as long as the agent
    /// runs, with no account, to the HTTP address `url`.
    Quick {
        /// The address the agent sends requests to, as `http://IP:PORT`.
        url: String,
    },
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
    pub sink: Option<Sink>,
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
}

impl State {
    /// The state as status and the dashboard name it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Up => "up",
            Self::Restarting => "restarting",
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
}

/// Why a tunnel could not be started, with the agent's last lines.
#[derive(Debug, thiserror::Error)]
#[error("{reason}{}", last_lines(.lines))]
pub struct StartError {
    /// What went wrong.
    pub reason: String,
    /// The last lines the agent wrote.
    pub lines: Vec<String>,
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

    match origin {
        Origin::Quick { url } => {
            line.push("--url".to_owned());
            line.push(url.clone());
        }
    }

    line.extend(args.iter().cloned());
    line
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

/// A tunnel: its agent under the supervisor, and what it last said of
/// itself.
pub struct Tunnel {
    supervisor: Supervisor,
    metrics: SocketAddr,
    quick: bool,
    lines: Lines,
    state: State,
    hostname: Option<String>,
    /// The hostname the tunnel last had while up, which outlasts a
    /// restart so that a new one is seen to be new.
    last_hostname: Option<String>,
    restarts: u64,
    asked_at: Instant,
}

impl Tunnel {
    /// Start the agent. The tunnel is not up yet: `wait_up` waits for
    /// it. A program that cannot be found or started is an error that
    /// says so.
    pub async fn start(setting: Setting) -> Result<Self, StartError> {
        let failed = |reason: String| StartError {
            reason,
            lines: Vec::new(),
        };

        let path = setting
            .env
            .iter()
            .find(|(name, _)| name == "PATH")
            .map(|(_, value)| std::ffi::OsString::from(value));
        let program =
            find(setting.command.as_deref(), &setting.cwd, path.as_deref()).map_err(failed)?;
        let metrics = free_port()
            .map_err(|error| failed(format!("no loopback port for the tunnel: {error}")))?;

        // The settings were checked when they were read. A caller that
        // built its arguments another way is held to the same rule
        // (issue 1333).

        muru_config::check_tunnel_args(&setting.args)
            .map_err(|error| failed(format!("the tunnel's args: {error}")))?;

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

        let spec = Spec {
            cwd: setting.cwd.clone(),
            env: environment(setting.env.clone()),
            identity: None,
            log: PathBuf::new(),
            relay: None,
            sink: Some(sink),
            stop_signal: libc::SIGTERM,
            stop_group: false,
            events: EVENTS,
        };

        // The agent is started again whenever it exits, for as long as
        // its user lasts: a tunnel that was up is never given up on.

        let policy = RestartPolicy::default();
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

        let supervisor = Supervisor::start(spec, policy, vec![instance], setting.grace)
            .await
            .map_err(|error| {
                failed(format!(
                    "{} could not be started: {error:#}",
                    program.display()
                ))
            })?;

        Ok(Self {
            supervisor,
            metrics,
            quick: matches!(setting.origin, Origin::Quick { .. }),
            lines,
            state: State::Starting,
            hostname: None,
            last_hostname: None,
            restarts: 0,
            asked_at: Instant::now(),
        })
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

        for report in self.supervisor.check().await {
            match report.change {
                Change::Exited(_) => {
                    self.state = State::Restarting;
                    self.hostname = None;
                }
                Change::Started { again: true } => self.restarts += 1,
                Change::Started { again: false } | Change::None => {}
            }

            events.push(Event {
                kind: report.kind,
                level: report.level,
                message: format!(
                    "the tunnel's agent {}",
                    report
                        .message
                        .strip_prefix("instance 0 ")
                        .unwrap_or(&report.message)
                ),
                up: None,
            });
        }

        let running = self
            .supervisor
            .instances()
            .next()
            .is_some_and(|instance| instance.state() == InstanceState::Running);

        // A tunnel that is up is asked less often than one coming up.

        let every = match self.state {
            State::Up => RECHECK_INTERVAL,
            State::Starting | State::Restarting => POLL_INTERVAL,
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
            (State::Starting | State::Restarting, None) => {}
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
        }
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

    /// The address of the agent's metrics server.
    pub fn metrics(&self) -> SocketAddr {
        self.metrics
    }

    /// Stop the agent, which is killed when it is still there at
    /// `kill_at`.
    pub async fn stop(self, kill_at: Instant) {
        self.supervisor.stop_until(kill_at).await;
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
        };

        assert_eq!(
            error.to_string(),
            "the tunnel was not ready within 30 seconds; its last lines:\n  ERR one\n  ERR two"
        );
        assert!(
            StartError {
                reason: "x".to_owned(),
                lines: Vec::new()
            }
            .to_string()
            .ends_with("; it wrote nothing")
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
