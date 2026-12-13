//! The daemon's side of its tunnel listeners (design specification
//! section 13.18, ADR 0143, issue 481): the agent of each, which the
//! tunnel module runs under a log relay so that it outlives the daemon.
//!
//! The listener itself is one of the edge's, bound and handed over with
//! the others. What is here is when the agent of each starts and stops
//! beside it. An agent starts once the edge can answer its requests: on
//! a start from nothing, when the releases the daemon restored or
//! applied are ready or have failed, and at once for a daemon that takes
//! over an edge that serves already. It stops before the edge stops
//! accepting, at a shutdown and when a reload removes its listener. A
//! tunnel that cannot be started never stops the daemon: it is said in
//! an event and tried again.
//!
//! An agent is started again by hand with `muructl tunnel restart`
//! (issue 1340), which is how a token changed in its store reaches a
//! tunnel that is up: a new agent is started beside the one that runs,
//! and the old one is stopped once the new one says it is connected, so
//! the tunnel's hostnames have a connector throughout.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use tokio::sync::oneshot;

use super::{Daemon, read_record, running_executable, write_record};
use crate::settings::TunnelSetting;
use crate::tunnel::{self, Tunnel};

/// The file of a tunnel's record among its runtime files.
pub(super) const RECORD: &str = "tunnel.toml";

/// How long, on a start from nothing, the agents wait for the releases
/// to be ready before they are started regardless, so that one release
/// that never starts does not keep every other application from the
/// tunnel.
const START_WAIT: Duration = Duration::from_secs(60);

/// How long after an agent could not be started it is tried again.
const RETRY_EVERY: Duration = Duration::from_secs(10);

/// The least an agent is told to give its requests in flight.
const LEAST_GRACE: Duration = Duration::from_secs(1);

/// How long the agent a restart by hand starts has to say it is
/// connected, before it is stopped and the one that runs is kept, when
/// whoever asked gave no time of their own.
const RESTART_READY_WITHIN: Duration = tunnel::READY_WITHIN;

/// What a restart of a tunnel's agent by hand did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Restarted {
    /// The tunnel listener's name.
    pub name: String,
    /// The agent that runs now.
    pub pid: u32,
    /// The agent it took over from, which has stopped; 0 when none ran.
    pub previous_pid: u32,
    /// How long the new agent took to say it was connected.
    pub ready: Duration,
    /// How long the old agent then took to stop.
    pub stopped: Duration,
}

/// Answers a restart by hand: what it did, or why it did nothing.
pub type RestartDone = oneshot::Sender<Result<Restarted, String>>;

/// A restart by hand that is under way: the agent started to take over
/// from the one that runs, until it says it is connected.
struct Replacement {
    /// The new agent.
    tunnel: Tunnel,
    /// When it was started.
    began: Instant,
    /// How long it has from then to say it is connected.
    within: Duration,
    /// Answered when the restart is over.
    done: RestartDone,
}

/// The slot of the agent that takes over from the one in `slot`: the
/// two alternate, so the relay's files of one are never the other's.
fn other_slot(slot: u32) -> u32 {
    u32::from(slot == 0)
}

/// A tunnel listener's agent under the daemon.
pub(super) struct Agent {
    /// The listener's tunnel, as the file gives it.
    setting: TunnelSetting,
    /// The agent, once it could be started or taken over.
    tunnel: Option<Tunnel>,
    /// Why it could not be, as last said, so that it is said once.
    failure: Option<String>,
    /// When it is tried again.
    retry_at: Instant,
    /// The record as last written.
    written: String,
    /// The agent a restart by hand started, until it takes over.
    replacing: Option<Replacement>,
}

/// A tunnel listener as status gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Brief {
    /// The listener's name.
    pub name: String,
    /// The socket its agent's requests arrive on, which is what the
    /// tunnel's hostnames are given as their service.
    pub socket: PathBuf,
    /// The agent that makes the tunnel.
    pub provider: &'static str,
    /// waiting, starting, up, restarting or failed.
    pub state: &'static str,
    /// The agent's process, while it has one.
    pub pid: Option<u32>,
    /// How often the agent was started again after an exit.
    pub restarts: u64,
    /// Why the agent could not be started, when it could not.
    pub detail: String,
}

/// What events about the tunnel called `name` are under.
fn subject(name: &str) -> String {
    format!("tunnel {name}")
}

/// What a tunnel's agent taken over from a daemon before was found as.
fn adoption_message(adopted: Option<&crate::supervisor::Adopted>) -> String {
    use crate::supervisor::Adopted;

    match adopted {
        Some(Adopted::Kept(pid)) => format!("the agent (pid {pid}) was taken over as it runs"),
        Some(Adopted::Ended { exit, .. }) => {
            format!("the agent {exit} while no daemon looked, and is started again")
        }
        Some(Adopted::Left(_)) => "the agent had exited and is left so".to_owned(),
        Some(Adopted::Gone) | None => {
            "the agent recorded was no longer there, and is started again".to_owned()
        }
    }
}

/// What a reload did to the tunnels' agents, from the process each
/// tunnel's had before and has after; none when it did nothing.
pub(super) fn agents_changed(
    before: &BTreeMap<String, Option<u32>>,
    after: &BTreeMap<String, Option<u32>>,
) -> Option<String> {
    let differing = |these: &BTreeMap<String, Option<u32>>,
                     those: &BTreeMap<String, Option<u32>>| {
        these
            .iter()
            .filter(|(name, pid)| those.get(*name) != Some(pid))
            .map(|(name, _)| name.clone())
            .collect::<Vec<_>>()
    };

    let stopped = differing(before, after);
    let started = differing(after, before);
    let mut clauses = Vec::new();

    if !stopped.is_empty() {
        clauses.push(format!("that of {} stopped", stopped.join(", ")));
    }

    if !started.is_empty() {
        clauses.push(format!("that of {} started", started.join(", ")));
    }

    (!clauses.is_empty()).then(|| clauses.join(", "))
}

impl Daemon {
    /// The tunnels' agents as the daemon starts, once its edge has the
    /// listeners. A daemon that took over an edge takes over the agents
    /// recorded beside it, and starts at once the agent of a tunnel that
    /// has none. One that started from nothing stops what an earlier
    /// daemon may have left and has the agents wait for the releases.
    pub(super) async fn begin_tunnels(&mut self) {
        if !self.booted {
            self.sync_tunnels().await;
            return;
        }

        self.clear_tunnels().await;

        if !self.tunnel_settings.is_empty() {
            self.tunnels_held = Some(Instant::now() + START_WAIT);
        }

        self.publish_tunnels();
    }

    /// On a start from nothing, stop the agents an earlier daemon
    /// recorded, which a daemon that was killed with its edge may have
    /// left running, and remove what is left of every tunnel's
    /// directories.
    async fn clear_tunnels(&mut self) {
        let files = self.locations.files().join(crate::listen::TUNNELS_DIR);

        for setting in &self.tunnel_settings {
            let dirs = self.locations.tunnel_dirs(&setting.name);
            let Some(record) = read_record::<tunnel::Record>(&dirs.files.join(RECORD)) else {
                continue;
            };

            let adopted = match self.tunnel_setting(setting, 0) {
                Ok(setting) => Tunnel::adopt(setting, &record).map_err(|error| error.to_string()),
                Err(error) => Err(error),
            };

            match adopted {
                Ok(tunnel) => tunnel.stop((Instant::now() + LEAST_GRACE).into()).await,
                Err(error) => {
                    tracing::warn!(
                        tunnel = %setting.name,
                        %error,
                        "the agent an earlier daemon recorded could not be looked for"
                    );
                }
            }
        }

        let _ = std::fs::remove_dir_all(files);

        // The sockets in the directory are the listeners'; a directory
        // there is an agent's relay's.

        let sockets = self.locations.run.path.join(crate::listen::TUNNELS_DIR);

        for entry in std::fs::read_dir(sockets).into_iter().flatten().flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }

    /// Bring under the daemon each tunnel the file names that is not
    /// yet: its recorded agent taken over, or one started.
    async fn sync_tunnels(&mut self) {
        for setting in self.tunnel_settings.clone() {
            if self.tunnels.contains_key(&setting.name) {
                continue;
            }

            let mut agent = Agent {
                setting,
                tunnel: None,
                failure: None,
                retry_at: Instant::now(),
                written: String::new(),
                replacing: None,
            };

            self.start_agent(&mut agent).await;
            self.tunnels.insert(agent.setting.name.clone(), agent);
        }

        self.publish_tunnels();
    }

    /// Where a tunnel's token is asked for at every start of its agent
    /// (issue 1340): the store the listener names, as the daemon has
    /// its stores then, so that a token changed in its store, or a
    /// store a reload changed, is what the next start has.
    fn token_source(&self, setting: &TunnelSetting) -> tunnel::TokenSource {
        let info = std::sync::Arc::clone(&self.info);
        let binding = setting.token.clone();

        tunnel::TokenSource::new(move || {
            let store = info
                .provisioning
                .secret_stores()
                .into_iter()
                .find(|store| store.name == binding.store);
            let binding = binding.clone();

            async move {
                let store = store.ok_or_else(|| {
                    format!(
                        "the token's store {} is not one of [secrets.store]",
                        binding.store
                    )
                })?;

                tunnel::Token::new(&store.resolve(&binding.key).await?)
            }
        })
    }

    /// What a tunnel's agent is run with: where its token is asked for,
    /// the daemon's clean environment, the service user under a root
    /// daemon, and a log relay whose directories and log are made here
    /// and given to that user. `slot` is which of the tunnel's agents it
    /// is.
    fn tunnel_setting(
        &self,
        setting: &TunnelSetting,
        slot: u32,
    ) -> Result<tunnel::Setting, String> {
        let name = &setting.name;
        let identity = self.service;
        let dirs = self.locations.tunnel_dirs(name);
        let log = self.locations.tunnel_log(name);

        // An empty directory of the runtime location may have been
        // removed by age, so the tunnels' is made again with the
        // agent's own.

        crate::listen::prepare_directories(&self.locations.run.path, identity)
            .map_err(|error| format!("preparing the tunnels' directory: {error}"))?;

        let mut owned = vec![dirs.sockets.clone(), dirs.files.clone()];

        for path in &owned {
            std::fs::create_dir_all(path)
                .map_err(|error| format!("creating {}: {error}", path.display()))?;
        }

        if let Some(parent) = log.parent() {
            let _ = std::fs::create_dir_all(parent);
        }

        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log);

        if let Some(identity) = identity {
            owned.push(log.clone());

            for path in &owned {
                identity.own(path).map_err(|error| {
                    format!(
                        "giving {} to the service user failed: {error}",
                        path.display()
                    )
                })?;
            }
        }

        let executable = running_executable()
            .map_err(|error| format!("finding the executable to start relays from: {error}"))?;

        Ok(tunnel::Setting {
            command: setting.command.clone(),
            args: setting.args.clone(),
            origin: tunnel::Origin::Token(self.token_source(setting)),
            grace: self.agent_grace(),
            cwd: dirs.files.clone(),
            env: self.daemon_base(None, identity),
            sink: None,
            identity,
            relay: Some(tunnel::Relay {
                executable,
                dirs,
                settings: self.relay_settings,
                title: subject(name),
                watcher: self.relay_watcher(&subject(name)),
            }),
            log,
            give_up_after: None,
            slot,
        })
    }

    /// Start a tunnel's agent, or take over the one recorded for it. A
    /// failure is said once for as long as it stays the same, and the
    /// agent is tried again.
    async fn start_agent(&self, agent: &mut Agent) {
        let name = agent.setting.name.clone();
        let record_path = self.locations.tunnel_dirs(&name).files.join(RECORD);
        let record = read_record::<tunnel::Record>(&record_path);

        let started = match self.tunnel_setting(&agent.setting, 0) {
            Ok(setting) => match &record {
                Some(record) => {
                    let adopted = Tunnel::adopt(setting.clone(), record);

                    // A daemon that was killed during a restart by hand
                    // left the agent it had started running with no
                    // record of it. The record names the other, so that
                    // one is stopped.

                    if let Ok(tunnel) = &adopted
                        && let Some(pid) =
                            tunnel::stop_unrecorded(&setting, other_slot(tunnel.slot()))
                    {
                        self.events.emit(
                            "tunnel.stopped",
                            &subject(&name),
                            "warning",
                            &format!(
                                "an agent (pid {pid}) that a restart had started beside the \
                                 recorded one, and no daemon had recorded, was asked to stop"
                            ),
                        );
                    }

                    adopted.map_err(|error| error.to_string())
                }
                None => Tunnel::start(setting)
                    .await
                    .map_err(|error| error.to_string()),
            },
            Err(error) => Err(error),
        };

        match started {
            Ok(tunnel) => {
                let socket = agent.setting.socket.display();

                let (kind, message) = match &record {
                    Some(_) => (
                        "tunnel.adopted",
                        format!(
                            "{}; its requests arrive on unix:{socket}",
                            adoption_message(tunnel.adopted())
                        ),
                    ),
                    None => (
                        "tunnel.started",
                        format!(
                            "the agent was started{}; its requests arrive on unix:{socket}",
                            match tunnel.status().pid {
                                Some(pid) => format!(" (pid {pid})"),
                                None => String::new(),
                            }
                        ),
                    ),
                };

                self.events.emit(kind, &subject(&name), "info", &message);
                agent.failure = None;
                agent.tunnel = Some(tunnel);
                agent.keep_record(&record_path);
            }
            Err(error) => {
                if agent.failure.as_ref() != Some(&error) {
                    self.events.emit(
                        "tunnel.failed",
                        &subject(&name),
                        "error",
                        &format!(
                            "the agent could not be started: {error}; it is tried again every \
                             {} seconds",
                            RETRY_EVERY.as_secs()
                        ),
                    );
                }

                agent.failure = Some(error);
                agent.retry_at = Instant::now() + RETRY_EVERY;
            }
        }
    }

    /// Look at the tunnels, once a second: start the agents that were
    /// waiting for the releases once those are ready or have failed, or
    /// the wait is over; reap an agent that exited and start one that
    /// is due; ask each whether its tunnel is up; and try again one that
    /// could not be started. `applying` is whether the files of the
    /// daemon's start are still being applied.
    pub(super) async fn check_tunnels(&mut self, applying: bool) {
        if let Some(until) = self.tunnels_held {
            let waiting = applying || !self.starting.is_empty();

            if waiting && Instant::now() < until {
                return;
            }

            if waiting {
                tracing::warn!(
                    "releases were still starting after {} seconds; the tunnels' agents are \
                     started regardless",
                    START_WAIT.as_secs()
                );
            }

            self.tunnels_held = None;
            self.sync_tunnels().await;
            return;
        }

        for name in self.tunnels.keys().cloned().collect::<Vec<_>>() {
            let Some(mut agent) = self.tunnels.remove(&name) else {
                continue;
            };

            match &mut agent.tunnel {
                Some(tunnel) => {
                    for event in tunnel.check().await {
                        self.events
                            .emit(event.kind, &subject(&name), event.level, &event.message);
                    }

                    agent.keep_record(&self.locations.tunnel_dirs(&name).files.join(RECORD));
                }
                None if Instant::now() >= agent.retry_at => self.start_agent(&mut agent).await,
                None => {}
            }

            if let Some(replacement) = agent.replacing.take() {
                self.follow_restart(&name, &mut agent, replacement).await;
            }

            self.tunnels.insert(name, agent);
        }

        self.publish_tunnels();
    }

    /// Start a tunnel's agent again by hand (issue 1340): a new agent is
    /// started beside the one that runs, with the token as its store
    /// has it now, and `follow_restart` has it take over once it says it
    /// is connected. A named tunnel takes several connectors at once, so
    /// its hostnames have one throughout. A tunnel with no agent, its
    /// token not in the store until now, has one started at once.
    /// `within` is how long the new agent has to be connected, 30
    /// seconds when none is given, and `done` is answered when the
    /// restart is over.
    pub(super) async fn restart_tunnel(
        &mut self,
        name: &str,
        within: Option<Duration>,
        done: RestartDone,
    ) {
        if !self
            .tunnel_settings
            .iter()
            .any(|setting| setting.name == name)
        {
            let _ = done.send(Err(format!("there is no tunnel listener {name}")));
            return;
        }

        let Some(mut agent) = self.tunnels.remove(name) else {
            let _ = done.send(Err(format!(
                "the agent of tunnel {name} has not been started yet: it waits for the \
                 releases of the daemon's start to be ready"
            )));
            return;
        };

        let within = within.unwrap_or(RESTART_READY_WITHIN);
        self.begin_restart(name, &mut agent, within, done).await;
        self.tunnels.insert(name.to_owned(), agent);
        self.publish_tunnels();
    }

    /// The first step of a restart by hand: the new agent is started,
    /// or, for a tunnel that has none, its agent.
    async fn begin_restart(
        &self,
        name: &str,
        agent: &mut Agent,
        within: Duration,
        done: RestartDone,
    ) {
        if agent.replacing.is_some() {
            let _ = done.send(Err(format!(
                "a restart of the agent of tunnel {name} is under way already"
            )));
            return;
        }

        let Some(running) = &agent.tunnel else {
            self.start_agent(agent).await;

            let _ = done.send(match (&agent.tunnel, &agent.failure) {
                (Some(tunnel), _) => Ok(Restarted {
                    name: name.to_owned(),
                    pid: tunnel.status().pid.unwrap_or(0),
                    previous_pid: 0,
                    ready: Duration::ZERO,
                    stopped: Duration::ZERO,
                }),
                (None, failure) => Err(format!(
                    "the agent of tunnel {name} could not be started: {}",
                    failure.as_deref().unwrap_or("no reason was given")
                )),
            });
            return;
        };

        let previous = running.status().pid;

        let started = match self.tunnel_setting(&agent.setting, other_slot(running.slot())) {
            Ok(setting) => Tunnel::start(setting)
                .await
                .map_err(|error| error.to_string()),
            Err(error) => Err(error),
        };

        match started {
            Ok(tunnel) => {
                let of =
                    |pid: Option<u32>| pid.map_or_else(String::new, |pid| format!(" (pid {pid})"));

                self.events.emit(
                    "tunnel.started",
                    &subject(name),
                    "info",
                    &format!(
                        "a new agent was started{} for a restart; it takes over from the \
                         agent{} once it is connected",
                        of(tunnel.status().pid),
                        of(previous)
                    ),
                );

                agent.replacing = Some(Replacement {
                    tunnel,
                    began: Instant::now(),
                    within,
                    done,
                });
            }
            Err(error) => {
                let _ = done.send(Err(format!(
                    "a new agent for tunnel {name} could not be started: {error}; the agent \
                     that runs was left as it is"
                )));
            }
        }
    }

    /// A restart by hand, looked at once a second: the new agent takes
    /// over when it says it is connected, and the old one is then
    /// stopped as at a shutdown, asked to and waited for while its
    /// requests in flight finish, on a task of its own so that the
    /// daemon is not kept from anything else. A new agent that is not
    /// connected within the time it was given, or was given up on, is
    /// stopped and the old one stays the tunnel's.
    async fn follow_restart(&self, name: &str, agent: &mut Agent, mut replacement: Replacement) {
        for event in replacement.tunnel.check().await {
            self.events
                .emit(event.kind, &subject(name), event.level, &event.message);
        }

        let status = replacement.tunnel.status();
        let waited = replacement.began.elapsed();

        if status.state != tunnel::State::Up {
            let gone = status.state == tunnel::State::Failed;

            if !gone && waited < replacement.within {
                agent.replacing = Some(replacement);
                return;
            }

            let why = match (gone, status.failure) {
                (true, Some(failure)) => format!("the new agent {failure}"),
                (true, None) => "the new agent kept exiting".to_owned(),
                (false, _) => format!(
                    "the new agent did not say it was connected within {}",
                    muru_config::format_duration(replacement.within)
                ),
            };

            let message =
                format!("{why}; it was stopped, and the agent that runs was left as it is");

            self.events
                .emit("tunnel.restart_failed", &subject(name), "warning", &message);
            let Replacement { tunnel, done, .. } = replacement;
            tokio::spawn(tunnel.stop((Instant::now() + LEAST_GRACE).into()));
            let _ = done.send(Err(format!("tunnel {name} was not restarted: {message}")));
            return;
        }

        // The new agent is the tunnel's from here, and the one recorded
        // for the next daemon.

        let Replacement { tunnel, done, .. } = replacement;
        let pid = status.pid.unwrap_or(0);
        let old = agent.tunnel.replace(tunnel);
        agent.failure = None;
        agent.keep_record(&self.locations.tunnel_dirs(name).files.join(RECORD));

        let previous_pid = old.as_ref().and_then(|old| old.status().pid).unwrap_or(0);
        let kill_at = Instant::now() + self.agent_grace();
        let events = self.events.clone();
        let name = name.to_owned();

        tokio::spawn(async move {
            let began = Instant::now();

            if let Some(old) = old {
                old.stop(kill_at.into()).await;
            }

            let stopped = began.elapsed();

            events.emit(
                "tunnel.restarted",
                &subject(&name),
                "info",
                &format!(
                    "a new agent (pid {pid}) was connected after {:.1} s and took over; the \
                     agent before it (pid {previous_pid}) stopped in {:.1} s",
                    waited.as_secs_f64(),
                    stopped.as_secs_f64()
                ),
            );

            let _ = done.send(Ok(Restarted {
                name,
                pid,
                previous_pid,
                ready: waited,
                stopped,
            }));
        });
    }

    /// How long an agent is given for its requests in flight when it is
    /// asked to stop: the shutdown budget less the edge's reserve.
    fn agent_grace(&self) -> Duration {
        self.shutdown
            .budget
            .saturating_sub(crate::shutdown::EDGE_RESERVE)
            .max(LEAST_GRACE)
    }

    /// Stop the agents of the tunnels named, each asked to at once and
    /// waited for, and killed when still there at `kill_at`; `then`
    /// says in the event what follows. What each left in its
    /// directories is removed.
    async fn stop_agents(&mut self, names: Vec<String>, kill_at: Instant, then: &str) {
        let began = Instant::now();
        let mut stops = Vec::new();

        for name in names {
            let Some(agent) = self.tunnels.remove(&name) else {
                continue;
            };

            let dirs = self.locations.tunnel_dirs(&name);

            // A restart by hand that had not finished is given up: the
            // agent it started goes with the one that runs.

            let replacing = agent.replacing.map(|replacement| {
                let _ = replacement.done.send(Err(format!(
                    "the agent of tunnel {name} was stopped before the new agent was connected"
                )));
                replacement.tunnel
            });

            let Some(tunnel) = agent.tunnel else {
                // An agent a daemon before recorded that could not be
                // taken over keeps its record, for a daemon that can.

                if let Some(replacing) = replacing {
                    replacing.kill();
                }

                if !dirs.files.join(RECORD).exists() {
                    dirs.remove();
                }

                continue;
            };

            stops.push(async move {
                let replacing = async {
                    if let Some(replacing) = replacing {
                        replacing.stop(kill_at.into()).await;
                    }
                };

                futures::future::join(tunnel.stop(kill_at.into()), replacing).await;
                dirs.remove();
                name
            });
        }

        for name in futures::future::join_all(stops).await {
            self.events.emit(
                "tunnel.stopped",
                &subject(&name),
                "info",
                &format!(
                    "the agent stopped in {:.1} s, {then}",
                    began.elapsed().as_secs_f64()
                ),
            );
        }

        self.publish_tunnels();
    }

    /// A shutdown's first step: every tunnel's agent is stopped, and
    /// waited for until `kill_at`, while the edge still accepts, so that
    /// the requests the agents have in flight are answered and Cloudflare
    /// sends no more.
    pub(super) async fn stop_tunnels(&mut self, kill_at: Instant) {
        self.tunnels_held = None;
        let names = self.tunnels.keys().cloned().collect();
        self.stop_agents(names, kill_at, "before the edge stops accepting")
            .await;
    }

    /// A reload's step before the edge is replaced on changed
    /// listeners: the agent of each tunnel the file no longer names, or
    /// names with other settings, is stopped while the edge still has
    /// its listener.
    pub(super) async fn stop_tunnels_not_in(&mut self, wanted: &[TunnelSetting], kill_at: Instant) {
        let names = self
            .tunnels
            .iter()
            .filter(|(_, agent)| !wanted.contains(&agent.setting))
            .map(|(name, _)| name.clone())
            .collect();
        self.stop_agents(
            names,
            kill_at,
            "as the configuration no longer has its listener as it was",
        )
        .await;
    }

    /// Take the tunnels to be those the file names whose listener the
    /// edge serves. A tunnel whose listener the edge still serves
    /// because it could not be replaced stays one.
    pub(super) fn set_tunnels(&mut self, wanted: Vec<TunnelSetting>) {
        let listeners = self.edge.listeners();
        let served = |setting: &TunnelSetting| {
            listeners
                .iter()
                .any(|(address, _)| address.unix() == Some(&setting.socket))
        };

        let mut settings: Vec<TunnelSetting> = wanted.into_iter().filter(&served).collect();

        for was in &self.tunnel_settings {
            if served(was) && !settings.iter().any(|setting| setting.name == was.name) {
                settings.push(was.clone());
            }
        }

        self.tunnel_settings = settings;
    }

    /// A reload's step after the edge has its listeners: the agent of
    /// each tunnel that has none is started, which starts again one
    /// that was stopped for a listener the edge could not be made to
    /// drop.
    pub(super) async fn follow_tunnels(&mut self, wanted: Vec<TunnelSetting>) {
        self.set_tunnels(wanted);

        if self.tunnels_held.is_none() {
            self.sync_tunnels().await;
        }

        self.publish_tunnels();
    }

    /// Leave every agent running under its relay for the next daemon,
    /// each with its record as it stands.
    pub(super) fn release_tunnels(&mut self) {
        for (name, mut agent) in std::mem::take(&mut self.tunnels) {
            agent.keep_record(&self.locations.tunnel_dirs(&name).files.join(RECORD));

            // The record has the agent that runs. One a restart by hand
            // started and that is not connected yet has no record for
            // the next daemon to take it over by, so it does not stay.

            if let Some(replacement) = agent.replacing {
                replacement.tunnel.kill();
                let _ = replacement.done.send(Err(format!(
                    "the daemon detached before the new agent of tunnel {name} was connected; \
                     the agent that runs was left as it is"
                )));
            }

            if let Some(tunnel) = agent.tunnel {
                tunnel.release();
            }
        }
    }

    /// Have each agent's relay open its log again by name.
    pub(super) fn reopen_tunnel_logs(&self) {
        for agent in self.tunnels.values() {
            if let Some(tunnel) = &agent.tunnel {
                tunnel.reopen_log();
            }

            if let Some(replacement) = &agent.replacing {
                replacement.tunnel.reopen_log();
            }
        }
    }

    /// The process of each tunnel's agent, by the tunnel's name, which a
    /// reload compares to say which were stopped and started.
    pub(super) fn tunnel_pids(&self) -> BTreeMap<String, Option<u32>> {
        self.tunnels
            .iter()
            .map(|(name, agent)| {
                let pid = agent.tunnel.as_ref().and_then(|tunnel| tunnel.status().pid);
                (name.clone(), pid)
            })
            .collect()
    }

    /// Publish the tunnels for the commands that show them.
    fn publish_tunnels(&self) {
        let briefs = self
            .tunnel_settings
            .iter()
            .map(|setting| {
                let agent = self.tunnels.get(&setting.name);
                let status = agent.and_then(|agent| agent.tunnel.as_ref().map(Tunnel::status));

                // A restart by hand under way is said, while nothing is
                // wrong.

                let taking_over = agent
                    .and_then(|agent| agent.replacing.as_ref())
                    .and_then(|replacement| replacement.tunnel.status().pid)
                    .map(|pid| {
                        format!(
                            "a new agent (pid {pid}) is starting, to take over once it is \
                             connected"
                        )
                    });

                // Why the agent could not be started: at first, or again
                // after an exit.

                let failure = agent.and_then(|agent| agent.failure.clone()).or_else(|| {
                    status
                        .as_ref()
                        .and_then(|status| status.failure.clone())
                        .map(|failure| format!("the agent {failure}"))
                });

                Brief {
                    name: setting.name.clone(),
                    socket: setting.socket.clone(),
                    provider: setting.provider.as_str(),
                    state: match (&status, &failure) {
                        (Some(status), _) => status.state.as_str(),
                        (None, Some(_)) => "failed",
                        (None, None) => "waiting",
                    },
                    pid: status.as_ref().and_then(|status| status.pid),
                    restarts: status.as_ref().map_or(0, |status| status.restarts),
                    detail: failure.or(taking_over).unwrap_or_default(),
                }
            })
            .collect();

        *self.info.tunnels.lock().expect("tunnels poisoned") = briefs;
    }
}

impl Agent {
    /// Write the agent's record for the next daemon when it is another
    /// than was last written.
    fn keep_record(&mut self, path: &std::path::Path) {
        let Some(tunnel) = &self.tunnel else {
            return;
        };

        let record = tunnel.record();
        let text = toml::to_string(&record).unwrap_or_default();

        if text != self.written {
            write_record(path, &record);
            self.written = text;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Issue 1340: the agent a restart starts beside the one that runs
    // has the other of the two slots, whichever that one has.

    #[test]
    fn a_restart_s_agent_has_the_other_slot() {
        assert_eq!(other_slot(0), 1);
        assert_eq!(other_slot(1), 0);
    }

    #[test]
    fn a_reload_says_which_tunnels_agents_it_stopped_and_started() {
        let agents = |pairs: &[(&str, Option<u32>)]| -> BTreeMap<String, Option<u32>> {
            pairs
                .iter()
                .map(|(name, pid)| ((*name).to_owned(), *pid))
                .collect()
        };

        let before = agents(&[("kept", Some(1)), ("gone", Some(2)), ("changed", Some(3))]);
        let after = agents(&[("kept", Some(1)), ("changed", Some(4)), ("new", None)]);

        assert_eq!(agents_changed(&before, &before), None);
        assert_eq!(
            agents_changed(&before, &after).as_deref(),
            Some("that of changed, gone stopped, that of changed, new started")
        );
    }
}
