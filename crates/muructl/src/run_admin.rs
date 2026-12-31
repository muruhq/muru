//! The admin socket of a development run (design specification sections
//! 11.7, 13.1 and 13.8): `muructl run` serves the admin protocol the
//! daemon does, so the commands that look into a release's workers or
//! read the edge's figures work against a run unchanged, and refuses the
//! ones that manage state a run does not have. The socket sits in the
//! run's own directory under the run directory, and the run's entry in
//! the instance registry names it, which is how a command finds it
//! without a flag.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context as _;
use muru_common::worker::WorkerName;
use muru_controller::events::EventFilter;
use muru_controller::host::{HostControl, WorkerReply};
use muru_controller::logs::Logs;
use muru_edge::Pools;
use muru_edge::access::AccessLog;
use muru_edge::metrics::{Mode, aggregate, edge_samples, exported, render};
use muru_proto::admin::v1 as pb;
use muru_proto::admin::v1::admin_server::{Admin, AdminServer};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_stream::Stream;
use tonic::{Request, Response, Status};

/// How long a debug operation without a period of its own may take.
const ASK_WAIT: Duration = Duration::from_secs(20);
/// The margin given to the host beyond an operation's own period.
const ASK_MARGIN: Duration = Duration::from_secs(15);

/// The host's control connection as the run and the admin service share
/// it: the connection of the release that serves, the requests waiting
/// for their answers, and the numbers that pair them (section 11.7).
#[derive(Default)]
pub struct HostLink {
    control: Option<HostControl>,
    last_request: u64,
    asked: HashMap<u64, oneshot::Sender<Result<Vec<WorkerReply>, String>>>,
}

/// The link, shared between the run's loop and the service.
pub type SharedHostLink = Arc<Mutex<HostLink>>;

impl HostLink {
    /// A release's host serves: its connection replaces the one before,
    /// whose requests still waiting are answered with why they cannot be.
    pub fn attach(&mut self, control: Option<HostControl>) {
        self.control = control;

        for (_, done) in self.asked.drain() {
            let _ = done.send(Err(
                "the release was replaced before its host answered".to_owned()
            ));
        }
    }

    /// The connection to the host that serves ended, or was made again
    /// (issue 988): the requests still waiting, which were asked on the
    /// connection that ended, are answered with why they cannot be.
    pub fn reattach(&mut self, control: Option<HostControl>) {
        self.control = control;

        for (_, done) in self.asked.drain() {
            let _ = done.send(Err(
                "the connection to the host ended before it answered".to_owned()
            ));
        }
    }

    /// Tell the host the edge routes by the workers it announced.
    pub fn acknowledge(&self, version: u64) {
        if let Some(control) = &self.control {
            control.acknowledge(version);
        }
    }

    /// Tell the host its events up to this number are recorded.
    pub fn recorded(&self, seq: u64) {
        if let Some(control) = &self.control {
            control.recorded(seq);
        }
    }

    /// The host answered a request, or said why no worker was asked.
    pub fn answer(&mut self, id: u64, workers: Vec<WorkerReply>, error: String) {
        if let Some(done) = self.asked.remove(&id) {
            let _ = done.send(if error.is_empty() {
                Ok(workers)
            } else {
                Err(error)
            });
        }
    }

    /// Have the host replace a worker for the memory guard (sections
    /// 7.7 and 13.9), or with `retire` scale its group in by it, saying
    /// why the host refused, if it does.
    pub fn recycle(&mut self, worker: &WorkerName, pid: u32, reason: &str, retire: bool) {
        let asked = self.ask(
            "recycle",
            Some(worker),
            &serde_json::json!({
                "pid": pid,
                "reason": reason,
                "cause": "container_memory",
                "retire": retire,
            }),
        );

        let answer = match asked {
            Ok(answer) => answer,
            Err(error) => {
                muru_common::muru_println!("worker {worker} could not be replaced: {error}");
                return;
            }
        };

        let worker = worker.clone();

        tokio::spawn(async move {
            if let Ok(Err(error)) = answer.await {
                muru_common::muru_println!("worker {worker} could not be replaced: {error}");
            }
        });
    }

    /// Section 13.9: bring a group to `processes` workers, as the
    /// autoscaler asks.
    pub fn scale(&mut self, group: &str, processes: u32) {
        let asked = self.ask(
            "scale",
            None,
            &serde_json::json!({"group": group, "processes": processes}),
        );

        if let Err(error) = asked {
            muru_common::muru_println!("group {group} could not be scaled: {error}");
        }
    }

    /// Send a request to the host, returning what the answer arrives on.
    fn ask(
        &mut self,
        op: &str,
        worker: Option<&WorkerName>,
        args: &serde_json::Value,
    ) -> Result<oneshot::Receiver<Result<Vec<WorkerReply>, String>>, String> {
        let Some(control) = &self.control else {
            return Err("the run has no control connection to its host".to_owned());
        };

        self.last_request += 1;
        let (done_tx, done_rx) = oneshot::channel();
        control.request(self.last_request, op, worker, args);
        self.asked.insert(self.last_request, done_tx);
        Ok(done_rx)
    }
}

/// The events a run keeps for `muructl events` (section 13.1): the last
/// `KEPT` its hosts raised, numbered from 1 as the daemon numbers its
/// own, in memory for the run's life, across reloads, and sent to each
/// watcher as they happen.
pub struct RunEvents {
    kept: Mutex<(u64, std::collections::VecDeque<pb::Event>)>,
    sender: broadcast::Sender<pb::Event>,
}

impl Default for RunEvents {
    fn default() -> Self {
        Self {
            kept: Mutex::new((0, std::collections::VecDeque::with_capacity(Self::KEPT))),
            sender: broadcast::channel(Self::KEPT).0,
        }
    }
}

impl RunEvents {
    /// How many events are kept, the oldest going first.
    pub const KEPT: usize = 256;

    /// Record an event and tell the watchers.
    pub fn record(&self, kind: &str, subject: &str, level: &str, message: &str) {
        self.record_at(kind, subject, level, message, None, None);
    }

    /// Record an event with its data that happened at `time_unix_ms`, or
    /// now when none is given, and tell the watchers: an event a host held while
    /// nothing was connected carries the time it was raised. A time
    /// ahead of the clock is taken as now.
    pub fn record_at(
        &self,
        kind: &str,
        subject: &str,
        level: &str,
        message: &str,
        data: Option<pb::EventData>,
        time_unix_ms: Option<u64>,
    ) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_millis() as u64);

        let level = match level {
            "error" | "warning" | "notice" => level,
            _ => "info",
        };

        let mut kept = self.kept.lock().expect("run events poisoned");
        kept.0 += 1;
        let event = pb::Event {
            sequence: kept.0,
            time_unix_ms: time_unix_ms.map_or(now, |happened| happened.min(now)),
            r#type: kind.to_owned(),
            subject: subject.to_owned(),
            level: level.to_owned(),
            message: message.to_owned(),
            data,
        };

        if kept.1.len() == Self::KEPT {
            kept.1.pop_front();
        }

        kept.1.push_back(event.clone());

        // Sent while the sequence is held, so watchers receive events
        // in their order (issue 1126): one numbered later never
        // overtakes this one, which a watcher would drop as sent.

        let _ = self.sender.send(event);
    }

    /// The events kept after a sequence number that a filter lets
    /// through, oldest first, at most `limit` of them.
    pub fn after(&self, after: u64, limit: usize, filter: &EventFilter) -> Vec<pb::Event> {
        self.kept
            .lock()
            .expect("run events poisoned")
            .1
            .iter()
            .filter(|event| event.sequence > after && lets_through(filter, event))
            .take(limit)
            .cloned()
            .collect()
    }

    /// The newest `count` events kept after a sequence number that a
    /// filter lets through, oldest first.
    pub fn latest(&self, after: u64, count: usize, filter: &EventFilter) -> Vec<pb::Event> {
        let kept = self.kept.lock().expect("run events poisoned");
        let mut events: Vec<pb::Event> = kept
            .1
            .iter()
            .rev()
            .take_while(|event| event.sequence > after)
            .filter(|event| lets_through(filter, event))
            .take(count)
            .cloned()
            .collect();

        events.reverse();
        events
    }

    /// The sequence and time of the oldest event kept.
    fn oldest(&self) -> Option<(u64, u64)> {
        self.kept
            .lock()
            .expect("run events poisoned")
            .1
            .front()
            .map(|event| (event.sequence, event.time_unix_ms))
    }

    /// Watch for events from now on.
    pub fn subscribe(&self) -> broadcast::Receiver<pb::Event> {
        self.sender.subscribe()
    }
}

/// Whether a filter lets through an event of the run's.
fn lets_through(filter: &EventFilter, event: &pb::Event) -> bool {
    filter.passes(
        &event.r#type,
        &event.subject,
        &event.level,
        event.time_unix_ms,
    )
}

/// What the service answers from: the run's facts, the edge's counters
/// and logs, and the host's control connection.
pub struct RunState {
    /// The application, as the run's log names it.
    pub app: String,
    /// The release that serves, by number.
    pub release: Arc<AtomicU32>,
    /// A detour's release, the ID the daemon gave it, which names the
    /// run to the daemon and to the application through every reload
    /// (issue 1107); none for a run or a serve.
    pub detour_release: Option<String>,
    /// The project directory.
    pub project: PathBuf,
    /// The run directory the hosts live under.
    pub run_dir: PathBuf,
    /// The admin socket.
    pub socket: PathBuf,
    /// The instance's ID, as its registry entry has it.
    pub instance_id: String,
    /// The addresses the edge serves, as URLs.
    pub listeners: Vec<String>,
    /// Where the dashboard is served, when it is.
    pub dashboard: Option<SocketAddr>,
    /// When the run started, Unix milliseconds.
    pub started_unix_ms: u64,
    /// The worker pools.
    pub pools: Arc<Pools>,
    /// The listeners' connection counts.
    pub connections: muru_edge::ConnectionCounts,
    /// The access log.
    pub access_log: Arc<AccessLog>,
    /// The request filters its lists name.
    pub filters: Arc<crate::run_filters::InForce>,
    /// Recent host and worker output.
    pub logs: Logs,
    /// The host's control connection.
    pub host: SharedHostLink,
    /// What the application is served with, for its commands.
    pub served: Arc<Served>,
    /// The run's quick tunnel (section 13.17); none without one.
    pub tunnel: Option<crate::run_tunnel::Shared>,
    /// A serve's named tunnel (section 13.18); none without one.
    pub named_tunnel: Option<crate::serve_tunnel::Shared>,
    /// The commands running through the admin socket, which the run's
    /// shutdown stops and waits for.
    pub commands: muru_controller::commands::Underway,
    /// The events the run's hosts raised.
    pub events: Arc<RunEvents>,
    /// The settings in force, each with where it came from.
    pub settings: Arc<std::sync::RwLock<crate::print_config::Settings>>,
    /// What `muructl status --processes` lists (section 13.10).
    pub processes: Arc<RunProcesses>,
    /// The request records a development run keeps (section 11.7); none
    /// under `--public` and `muructl serve`.
    pub recorder: Option<Arc<muru_edge::recorder::Recorder>>,
    /// The history the run records every second (section 10.7), with
    /// or without a dashboard to draw it.
    pub history: Arc<muru_dashboard::History>,
    /// The import reports of the last few loads (section 6.18).
    pub imports: Arc<ImportReports>,
    /// The project's services, which the run supervises (section 9.17).
    pub services: crate::run_services::Shared,
    /// The application's places (issues 849 and 850).
    pub places: muru_controller::places::Places,
    /// The places and vars as `debug inspect` lists them (issue 1054),
    /// with the layer of the run each came from.
    pub named: muru_controller::places::Listing,
    /// The upload spool.
    pub spool: Option<PathBuf>,
    /// The caps on what the application may ask for a request, each
    /// with what set it (issue 1255).
    pub caps: Vec<pb::RequestCap>,
    /// The directories the run writes to, whose file systems its status
    /// gives (issue 1258), and what its metrics say of them and of the
    /// cgroup (issue 1261).
    pub system: Arc<SystemSamples>,
}

/// The import reports of a run's last few loads (section 6.18), each
/// under the release whose host sent it, the newest last: a run and
/// `muructl serve`, which has no state directory, keep them in memory.
#[derive(Debug, Default)]
pub struct ImportReports {
    inner: Mutex<(
        muru_controller::host::ImportsParts,
        std::collections::VecDeque<(String, String)>,
    )>,
}

impl ImportReports {
    /// How many loads' reports are kept.
    pub const KEPT: usize = 4;

    /// Take one part of a report a host sent, keeping the report once the
    /// last part has arrived, in place of one the same release sent.
    pub fn take(&self, release: &str, part: usize, parts: usize, data: String) {
        let mut inner = self.inner.lock().expect("import reports poisoned");
        let (pending, kept) = &mut *inner;

        let Some(text) = pending.take(part, parts, data) else {
            return;
        };

        kept.retain(|(of, _)| of != release);
        kept.push_back((release.to_owned(), text));

        while kept.len() > Self::KEPT {
            kept.pop_front();
        }
    }

    /// The report of a release's load, if it is one of those kept.
    pub fn of(&self, release: &str) -> Option<String> {
        let inner = self.inner.lock().expect("import reports poisoned");

        inner
            .1
            .iter()
            .find(|(of, _)| of == release)
            .map(|(_, text)| text.clone())
    }
}

/// What `muructl status --processes` lists of a development run or a
/// `muructl serve` (section 13.10): the process itself, controller and
/// edge in one, its host and log relay, and the workers as the host
/// announced them, with the live figures sampled every second.
pub struct RunProcesses {
    /// run or serve.
    pub mode: &'static str,
    /// The application, as the run's log names it.
    pub app: String,
    /// The entrypoint, which the host's row names.
    pub entrypoint: String,
    /// The worker groups, the default first.
    pub groups: Vec<String>,
    /// The addresses the edge serves.
    pub listeners: Vec<muru_edge::Address>,
    /// When the run started, Unix milliseconds.
    pub started_unix_ms: u64,
    /// The release that serves, by number.
    pub release: Arc<AtomicU32>,
    /// The live figures.
    pub live: muru_controller::processes::Live,
    /// Each process's CPU time when last read.
    pub cpu: Arc<muru_controller::processes::CpuMeter>,
    /// The container's limits and the memory guard, under `muructl
    /// serve` in a cgroup v2 (sections 7.7 and 13.9).
    pub limits: crate::serve_limits::SharedReport,
    /// The groups' scaling under `muructl serve` (section 13.9), once it
    /// has started.
    pub scaling: std::sync::OnceLock<crate::serve_scaling::Shared>,
    /// What reads the groups' signals for their diagnoses (issue 1297):
    /// the scaling under serve, and in a development run the same with
    /// every count fixed, which nothing acts on.
    pub diagnosing: std::sync::OnceLock<crate::serve_scaling::Shared>,
    seen: Mutex<Seen>,
}

/// What the run's loop last saw of its host.
#[derive(Debug, Default)]
struct Seen {
    host: Option<u32>,
    relay: Option<u32>,
    workers: Vec<muru_controller::host::HostWorker>,
    status: Vec<muru_controller::host::WorkerStatus>,
    /// What the default mount runs as, once the host has said.
    interface: String,
}

impl RunProcesses {
    /// What the run lists, before its host has announced any worker,
    /// with the report the limits are kept in under `muructl serve`.
    pub fn new(
        mode: &'static str,
        app: String,
        entrypoint: String,
        groups: Vec<String>,
        listeners: Vec<muru_edge::Address>,
        release: Arc<AtomicU32>,
        limits: crate::serve_limits::SharedReport,
    ) -> Arc<Self> {
        Arc::new(Self {
            mode,
            app,
            entrypoint,
            groups,
            listeners,
            started_unix_ms: muru_controller::model::now_unix_ms(),
            release,
            live: muru_controller::processes::Live::default(),
            cpu: Arc::default(),
            limits,
            scaling: std::sync::OnceLock::new(),
            diagnosing: std::sync::OnceLock::new(),
            seen: Mutex::default(),
        })
    }

    /// The mode whose families the run's metrics give (issue 1325).
    pub fn metrics_mode(&self) -> Mode {
        match self.mode {
            "serve" => Mode::Serve,
            _ => Mode::Run,
        }
    }

    /// The serving host's pid and its relay's, as they are now; a new
    /// host has announced no workers yet.
    pub fn host(&self, host: Option<u32>, relay: Option<u32>) {
        let mut seen = self.seen.lock().expect("run processes poisoned");

        if seen.host != host {
            seen.workers.clear();
            seen.status.clear();
        }

        seen.host = host;
        seen.relay = relay;
    }

    /// The workers the host announced.
    /// The workers the host announced last, with what each mount runs
    /// as when it said; an announcement naming no interface leaves the
    /// last.
    pub fn workers(
        &self,
        workers: Vec<muru_controller::host::HostWorker>,
        interfaces: &[(String, String)],
    ) {
        let mut seen = self.seen.lock().expect("run processes poisoned");
        seen.workers = workers;

        let interface = muru_controller::processes::default_interface(interfaces);

        if !interface.is_empty() {
            seen.interface = interface;
        }
    }

    /// What every worker last reported.
    pub fn statuses(&self) -> Vec<muru_controller::host::WorkerStatus> {
        self.seen
            .lock()
            .expect("run processes poisoned")
            .status
            .clone()
    }

    /// The release the run serves now, as its metrics label it.
    pub fn release(&self) -> String {
        format!("r{}", self.release.load(Ordering::Relaxed))
    }

    /// The edge's samples, with the CPU the workers use counted in the
    /// groups' utilization, as the daemon gives them.
    pub fn edge_samples(
        &self,
        access_log: &AccessLog,
        routing: &muru_edge::routing::Routing,
        connections: &muru_edge::ConnectionCounts,
    ) -> Vec<muru_edge::metrics::Sample> {
        let mut samples = edge_samples(access_log, routing, connections);
        self.count_cores(&mut samples);
        samples
    }

    /// Count the CPU the workers use in the groups' utilization among
    /// the edge's samples.
    pub fn count_cores(&self, samples: &mut [muru_edge::metrics::Sample]) {
        if let Some(groups) = self.diagnosing.get() {
            let groups = groups.lock().expect("scaling poisoned");
            let ((app, release), scalers) = groups.scaled();
            muru_controller::samples::count_cores(samples, app, release, scalers);
        }
    }

    /// What the workers last reported.
    pub fn status(&self, status: Vec<muru_controller::host::WorkerStatus>) {
        self.seen.lock().expect("run processes poisoned").status = status;
    }

    /// Take one second's reading of the live figures, from the edge's
    /// samples and the workers' last reports.
    pub fn observe(&self, samples: &[muru_edge::metrics::Sample]) {
        let release = format!("r{}", self.release.load(Ordering::Relaxed));
        let status = self
            .seen
            .lock()
            .expect("run processes poisoned")
            .status
            .clone();
        self.live
            .observe(samples, &[(self.app.clone(), release, status)]);
    }

    /// The processes the run supervises, the run first.
    fn known(&self) -> Vec<muru_controller::processes::Known> {
        use muru_controller::processes::{Known, worker_phrase};

        let me = std::process::id();
        let seen = self.seen.lock().expect("run processes poisoned");
        let release = format!("r{}", self.release.load(Ordering::Relaxed));
        let listening: Vec<(muru_edge::Address, bool)> = self
            .listeners
            .iter()
            .map(|address| (address.clone(), false))
            .collect();

        let mut known = vec![Known {
            pid: me,
            role: self.mode,
            what: format!("controller and edge, {}", ports(&listening)),
            ..Known::default()
        }];

        if let Some(host) = seen.host {
            known.push(Known {
                pid: host,
                parent: me,
                role: "host",
                what: format!("{} ({release})", self.entrypoint),
                app: self.app.clone(),
                release: release.clone(),
                groups: self.groups.clone(),
                interface: seen.interface.clone(),
                state: "serving".to_owned(),
                ..Known::default()
            });

            for worker in &seen.workers {
                known.push(Known {
                    pid: worker.pid,
                    parent: host,
                    role: "worker",
                    what: worker_phrase(
                        &worker.group,
                        worker.index,
                        &worker.state,
                        self.groups.len() > 1,
                    ),
                    app: self.app.clone(),
                    release: release.clone(),
                    group: worker.group.clone(),
                    index: Some(worker.index),
                    socket: Some(worker.socket.clone()),
                    interface: seen.interface.clone(),
                    ..Known::default()
                });
            }
        }

        if let (Some(relay), Some(host)) = (seen.relay, seen.host) {
            known.push(Known {
                pid: relay,
                parent: host,
                spawned_by: me,
                role: "relay",
                what: "output to muructl".to_owned(),
                app: self.app.clone(),
                release: release.clone(),
                ..Known::default()
            });
        }

        for command in muru_controller::commands::running() {
            known.push(Known {
                pid: command.pid,
                parent: me,
                role: "command",
                what: format!("{}@{} {}", command.app, command.release, command.label),
                app: command.app,
                release: command.release,
                ..Known::default()
            });
        }

        known
    }

    /// The answer to ListProcesses, which the dashboard shows as well.
    pub async fn snapshot(&self, request: pb::ListProcessesRequest) -> pb::Processes {
        let header = muru_controller::processes::Header {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            mode: self.mode.to_owned(),
            started_unix_ms: self.started_unix_ms,
            limits: self.limits.lock().expect("limits report poisoned").clone(),
            state_dir: String::new(),
            diagnoses: self
                .diagnosing
                .get()
                .map(|scaling| scaling.lock().expect("scaling poisoned").diagnoses())
                .unwrap_or_default(),
        };

        muru_controller::processes::snapshot(
            self.known(),
            request,
            header,
            Arc::clone(&self.cpu),
            &self.live,
        )
        .await
    }
}

/// The ports listened on, as `:8080, :8443`, a Unix socket as `unix:`
/// and its path.
fn ports(listeners: &[(muru_edge::Address, bool)]) -> String {
    listeners
        .iter()
        .map(|(address, _)| match address.tcp() {
            Some(address) => format!(":{}", address.port()),
            None => address.to_string(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// What the run serves the application with, which a command of the
/// project runs with too (section 9.12): the interpreter and the runtime
/// library's directory, which a rebuilt environment replaces, and the
/// project's environment variables.
pub struct Served {
    /// The interpreter, and the runtime library's directory when the
    /// environment's own `muru` is not used.
    pub interpreter: Mutex<(PathBuf, Option<PathBuf>)>,
    /// The project's environment variables.
    pub env: Vec<(String, String)>,
    /// The address of the run's tunnel (section 13.17), which a new
    /// name replaces; none without a tunnel.
    pub tunnel_url: Mutex<Option<String>>,
    /// What the application's processes start from when the environment
    /// is clean (issue 1052); none when the run passes its own on.
    pub base: Option<Vec<(String, String)>>,
    /// What the project's secrets are bound to (issue 1185).
    pub secrets: std::sync::Arc<crate::secret_bindings::Bindings>,
}

impl Served {
    /// A rebuilt environment's interpreter and runtime library.
    pub fn replace(&self, python: PathBuf, pythonpath: Option<PathBuf>) {
        *self.interpreter.lock().expect("interpreter poisoned") = (python, pythonpath);
    }

    /// The address of the run's tunnel, as the workers are given it.
    pub fn tunnel_url(&self) -> Option<String> {
        self.tunnel_url.lock().expect("tunnel url poisoned").clone()
    }

    /// The tunnel has this address now.
    pub fn set_tunnel_url(&self, url: Option<String>) {
        *self.tunnel_url.lock().expect("tunnel url poisoned") = url;
    }

    /// The project's environment variables, with the tunnel's address
    /// as it is now.
    pub fn env(&self) -> Vec<(String, String)> {
        let mut env = self.env.clone();
        crate::run_tunnel::set_env(&mut env, self.tunnel_url().as_deref());
        env
    }
}

/// The release as a run names it to the application and in `muructl
/// status`: a detour's ID, which the daemon gave it and which holds
/// through every reload (issue 1107), else `r` and the number of the
/// release that serves, as the run's log names it.
pub fn release_name(detour: Option<&str>, number: u32) -> String {
    detour.map_or_else(|| format!("r{number}"), str::to_owned)
}

/// Whether a target's release names the one that serves: none, the
/// release as the log names it, or a detour's ID.
fn names_serving(asked: &str, serving: &str, detour: Option<&str>) -> bool {
    asked.is_empty() || asked == serving || detour == Some(asked)
}

impl RunState {
    /// What a command of the project runs with, as the release that
    /// serves does.
    fn command_context(&self, release: String) -> crate::project_commands::Context {
        let (python, pythonpath) = self
            .served
            .interpreter
            .lock()
            .expect("interpreter poisoned")
            .clone();

        crate::project_commands::Context {
            app: self.app.clone(),
            places: self.places.clone().for_release(&release),
            release,
            project: self.project.clone(),
            python,
            pythonpath,
            env: self.served.env(),
            base: self.served.base.clone(),
            secrets: std::sync::Arc::clone(&self.served.secrets),
        }
    }

    /// The release that serves, as the log names it.
    pub fn release_id(&self) -> String {
        format!("r{}", self.release.load(Ordering::Relaxed))
    }

    /// The release as the application and `muructl status` name it.
    pub fn release_named(&self) -> String {
        release_name(
            self.detour_release.as_deref(),
            self.release.load(Ordering::Relaxed),
        )
    }

    /// Check that a target names this run: its application, or none, and
    /// the release that serves, or none; a detour's ID names the release
    /// that serves too.
    pub fn target(&self, app: &str, release: &str) -> Result<String, String> {
        if !app.is_empty() && app != self.app {
            return Err(format!(
                "no application {app} here: this is the development run of {}",
                self.app
            ));
        }

        let serving = self.release_id();

        if !names_serving(release, &serving, self.detour_release.as_deref()) {
            return Err(format!(
                "{}@{release} is not serving: the development run is at release {serving}",
                self.app
            ));
        }

        Ok(serving)
    }

    /// Ask the host something of the workers and wait for the answers,
    /// as the daemon does for `muructl debug` (section 11.7). What the
    /// daemon records as an event, the run prints.
    pub async fn ask(
        &self,
        op: &str,
        worker: Option<WorkerName>,
        args: serde_json::Value,
    ) -> Result<Vec<WorkerReply>, String> {
        let wait = args
            .get("timeout_s")
            .and_then(serde_json::Value::as_f64)
            .map_or(ASK_WAIT, |seconds| {
                Duration::from_secs_f64(seconds.clamp(0.0, 3600.0)) + ASK_MARGIN
            });
        let whom = worker.as_ref().map_or_else(
            || "every worker".to_owned(),
            |worker| format!("worker {worker}"),
        );

        match op {
            "attach" => {
                muru_common::muru_println!("debug.attached: a debugger session opened in {whom}")
            }
            "exec" => {
                let code: String = args
                    .get("code")
                    .and_then(|code| code.as_str())
                    .unwrap_or_default()
                    .chars()
                    .take(200)
                    .collect();
                muru_common::muru_println!("debug.exec: ran code in {whom}: {code}");
            }
            "profile" | "trace" | "memory" => {
                let seconds = args
                    .get("duration_s")
                    .and_then(serde_json::Value::as_f64)
                    .unwrap_or(0.0);
                muru_common::muru_println!("debug.{op}: {op} of {whom} for {seconds} s");
            }
            _ => {}
        }

        ask(&self.host, op, worker.as_ref(), &args, wait).await
    }
}

/// Ask the host something of the workers through the shared link and
/// wait for the answers.
pub async fn ask(
    host: &SharedHostLink,
    op: &str,
    worker: Option<&WorkerName>,
    args: &serde_json::Value,
    wait: Duration,
) -> Result<Vec<WorkerReply>, String> {
    let answer = host
        .lock()
        .expect("host link poisoned")
        .ask(op, worker, args)?;
    tokio::time::timeout(wait, answer)
        .await
        .map_err(|_| format!("the host did not answer in {} seconds", wait.as_secs()))?
        .map_err(|_| "the run is stopping".to_owned())?
}

/// What the dashboard's worker pages ask of a run's workers (section
/// 10.7), answered through the shared link as `muructl debug` is.
pub fn debug_source(
    host: SharedHostLink,
    app: String,
    release: Arc<AtomicU32>,
) -> muru_dashboard::DebugSource {
    Arc::new(move |asked: muru_dashboard::DebugAsk| {
        let host = Arc::clone(&host);
        let app = app.clone();
        let release = Arc::clone(&release);
        Box::pin(async move {
            let serving = format!("r{}", release.load(Ordering::Relaxed));

            if asked.app != app || asked.release != serving {
                return Err(format!(
                    "{}@{} is not serving: this run is at {app}@{serving}",
                    asked.app, asked.release
                ));
            }

            let args = if asked.op == "memory" {
                serde_json::json!({
                    "trace": false,
                    "snapshot": "",
                    "duration_s": 0.0,
                    "top": 20,
                    "timeout_s": 30.0,
                })
            } else {
                serde_json::json!({})
            };
            let wait = args
                .get("timeout_s")
                .and_then(serde_json::Value::as_f64)
                .map_or(ASK_WAIT, |seconds| {
                    Duration::from_secs_f64(seconds) + ASK_MARGIN
                });
            let replies = ask(&host, &asked.op, asked.worker.as_ref(), &args, wait).await?;
            Ok(muru_dashboard::DebugAnswer {
                release: asked.release,
                workers: replies
                    .into_iter()
                    .map(|reply| muru_dashboard::WorkerAnswer {
                        index: reply.index,
                        group: reply.group,
                        pid: reply.pid,
                        ok: reply.ok,
                        error: (!reply.error.is_empty()).then_some(reply.error),
                        result: serde_json::from_str(&reply.result_json).ok(),
                    })
                    .collect(),
            })
        })
    })
}

/// A worker a restart marked, or left, as the admin API names it.
fn marked_worker(reply: WorkerReply) -> pb::Worker {
    pb::Worker {
        index: reply.index,
        pid: reply.pid,
        group: reply.group,
        ..pb::Worker::default()
    }
}

/// What a run keeps of each release it has served for its metrics
/// (section 11.1), by application and release: the counts the daemon
/// keeps of a release too, and what the workers of the release that
/// serves last reported. A process runs one application, so one table
/// serves it.
static RELEASES: Mutex<BTreeMap<(String, String), Kept>> = Mutex::new(BTreeMap::new());

/// One release's counts, and its workers' last reports while it serves.
#[derive(Default)]
struct Kept {
    counts: muru_controller::samples::ReleaseCounts,
    workers: Vec<muru_controller::host::WorkerStatus>,
}

/// Change what is kept of a release.
fn keep(app: &str, release: &str, change: impl FnOnce(&mut Kept)) {
    let mut releases = RELEASES.lock().expect("releases poisoned");
    change(
        releases
            .entry((app.to_owned(), release.to_owned()))
            .or_default(),
    );
}

/// Section 11.1: count a host's event about a worker, as the daemon
/// counts it, when it is a replacement or an exit.
pub fn count_worker_event(app: &str, release: &str, kind: &str, group: &str, reason: &str) {
    keep(app, release, |kept| {
        kept.counts.count_event(kind, group, reason);
    });
}

/// Note what a release's relay reports it has dropped of its output so
/// far (section 11.3).
pub fn set_output_dropped(app: &str, release: &str, total: u64) {
    keep(app, release, |kept| {
        kept.counts.output_dropped = Some(total);
    });
}

/// Note how long a release's host took to load the application (issue
/// 753).
pub fn set_release_load(app: &str, release: &str, ms: u64) {
    keep(app, release, |kept| kept.counts.load_ms = Some(ms));
}

/// Note the swaps a release's host says are waiting, by group (section
/// 7.8), in place of what any release's host said before.
pub fn set_swaps_waiting(app: &str, release: &str, waiting: BTreeMap<String, u32>) {
    let mut releases = RELEASES.lock().expect("releases poisoned");

    for kept in releases.values_mut() {
        kept.counts.swaps_waiting.clear();
    }

    releases
        .entry((app.to_owned(), release.to_owned()))
        .or_default()
        .counts
        .swaps_waiting = waiting;
}

/// Note what a release's workers last reported, in place of what the
/// workers of any release of the application reported before: the
/// release that serves now is the one whose workers there are.
pub fn set_worker_statuses(
    app: &str,
    release: &str,
    workers: &[muru_controller::host::WorkerStatus],
) {
    let mut releases = RELEASES.lock().expect("releases poisoned");

    for ((of_app, _), kept) in releases.iter_mut() {
        if of_app == app {
            kept.workers.clear();
        }
    }

    releases
        .entry((app.to_owned(), release.to_owned()))
        .or_default()
        .workers = workers.to_vec();
}

/// The workers listening for requests in each release `routing` holds,
/// by group.
fn ready_workers(routing: &muru_edge::routing::Routing) -> Ready {
    routing
        .app_pools()
        .iter()
        .map(|pools| {
            let (app, release) = pools.labels();
            let groups = pools
                .pools()
                .into_iter()
                .map(|(group, pool)| (group, pool.workers().len()))
                .collect();

            ((app.to_owned(), release.to_owned()), groups)
        })
        .collect()
}

/// Each release's workers listening for requests, by group.
type Ready = BTreeMap<(String, String), Vec<(String, usize)>>;

/// The samples of every release the run has served (issue 1325), from
/// the builders the daemon's metrics use: the workers `ready`, what the
/// workers last reported and the counts kept, with what the autoscalers
/// of the release `scaled` names want and have done, which a serve has
/// (issue 1323). A release that no longer serves keeps its counts, as a
/// counter has to, and has no workers.
fn release_samples(ready: &Ready, scaled: Option<Scaled<'_>>) -> Vec<muru_edge::metrics::Sample> {
    let releases = RELEASES.lock().expect("releases poisoned");
    let now = std::time::Instant::now();
    let nothing = Kept::default();
    let mut samples = Vec::new();
    let keys: std::collections::BTreeSet<&(String, String)> =
        releases.keys().chain(ready.keys()).collect();

    for key in keys {
        let kept = releases.get(key).unwrap_or(&nothing);

        let scalers = match scaled {
            Some(((app, release), scalers)) if (app, release) == (&*key.0, &*key.1) => scalers,
            _ => &[],
        };

        samples.extend(muru_controller::samples::release_samples(
            &muru_controller::samples::Release {
                app: &key.0,
                release: &key.1,
                ready: ready.get(key).map_or(&[], Vec::as_slice),
                workers: &kept.workers,
                counts: &kept.counts,
                scalers,
            },
            now,
        ));
    }

    samples
}

/// A release, as application and release, with its groups' autoscalers.
type Scaled<'a> = (
    (&'a str, &'a str),
    &'a [muru_controller::scaling::GroupScaling],
);

/// The restart of every worker the host has under way, as it last said
/// how far it had got; none when none is.
static RESTART: Mutex<Option<pb::RestartStatus>> = Mutex::new(None);

/// Note how far the host's restart of every worker has got, or that
/// none is under way.
pub fn set_restart(restart: Option<pb::RestartStatus>) {
    *RESTART.lock().expect("restart poisoned") = restart;
}

fn restart_under_way() -> Option<pb::RestartStatus> {
    RESTART.lock().expect("restart poisoned").clone()
}

/// What a run's and a serve's metrics say of where they run (section
/// 11.1, issue 1261), beside the request figures: the file systems
/// their directories are on and, under `muructl serve` in a cgroup v2,
/// the cgroup's figures; and of the project's services they supervise
/// (issue 1324), which a serve has before its application is served.
/// Built once at the start and shared by the admin socket, the serve's
/// admin port and the dashboard, so the three agree.
pub struct SystemSamples {
    /// The directories the run writes to, which its status gives too.
    pub dirs: Vec<muru_controller::filesystems::Dir>,
    /// The project's services.
    services: crate::run_services::Shared,
    /// The container's limits as the memory check last read them; none
    /// for a development run and outside a cgroup v2.
    limits: crate::serve_limits::SharedReport,
}

impl SystemSamples {
    /// How long a scrape waits for the file systems to answer, which is
    /// what the daemon's waits.
    const FILE_SYSTEMS: Duration = Duration::from_secs(2);

    /// The samples of `dirs`' file systems, of `services` and of the
    /// limits `limits` holds.
    pub fn new(
        dirs: Vec<muru_controller::filesystems::Dir>,
        services: crate::run_services::Shared,
        limits: crate::serve_limits::SharedReport,
    ) -> Arc<Self> {
        Arc::new(Self {
            dirs,
            services,
            limits,
        })
    }

    /// The report the limits are kept in, for the memory check to fill.
    pub fn limits(&self) -> crate::serve_limits::SharedReport {
        Arc::clone(&self.limits)
    }

    /// The samples now: the file systems asked off the runtime and left
    /// out when one does not answer in time, so a file system that
    /// hangs holds no scrape up, then the cgroup's figures as last
    /// read, with no read of the cgroup for the scrape, and the
    /// services as they are.
    pub async fn samples(&self) -> Vec<muru_edge::metrics::Sample> {
        let mut samples = self.services.lock().await.samples();

        let asked = {
            let dirs = self.dirs.clone();

            tokio::time::timeout(
                Self::FILE_SYSTEMS,
                tokio::task::spawn_blocking(move || {
                    muru_controller::filesystems::systems(
                        &dirs,
                        &muru_controller::filesystems::Threshold::default(),
                    )
                }),
            )
            .await
        };

        if let Ok(Ok(systems)) = asked {
            samples.extend(muru_controller::filesystems::samples(&systems));
        }

        // Issue 1323: with a memory limit, what the serve admits its
        // scale-outs against, as the daemon gives its node's budget.

        if let Some(limits) = &*self.limits.lock().expect("limits report poisoned") {
            samples.extend(muru_controller::filesystems::cgroup_samples(limits));
            samples.extend(muru_controller::samples::budget_samples(
                (limits.memory_max > 0)
                    .then(|| crate::serve_scaling::budget_memory(limits.memory_max)),
            ));
        }

        samples
    }

    /// The Prometheus text of these samples alone, which is what a
    /// serve's `/metrics` gives until its application is served.
    pub async fn text(&self) -> String {
        render(&aggregate(exported(Mode::Serve, self.samples().await)))
    }
}

/// The Prometheus text of a run or a serve: the edge's sample set, what
/// the daemon's metrics give of a release too, and what `system` gives
/// of the file systems and the cgroup, less the families the mode of
/// `processes` does not export. `/metrics` on the dashboard and on the
/// serve's admin port show the same.
pub async fn metrics_text(
    pools: &Pools,
    access_log: &AccessLog,
    connections: &muru_edge::ConnectionCounts,
    system: &SystemSamples,
    processes: &RunProcesses,
) -> String {
    let system = system.samples().await;
    let routing = pools.current();

    // Issue 1323: under serve, the autoscalers of the release it scales.

    let releases = {
        let scaling = processes
            .scaling
            .get()
            .map(|scaling| scaling.lock().expect("scaling poisoned"));

        release_samples(
            &ready_workers(&routing),
            scaling.as_ref().map(|scaling| scaling.scaled()),
        )
    };

    let samples = processes
        .edge_samples(access_log, &routing, connections)
        .into_iter()
        .chain(releases)
        .chain(system);
    render(&aggregate(exported(processes.metrics_mode(), samples)))
}

/// A development run as discovery sees it (section 13.8), from its
/// registry record; and what `muructl serve` writes beside its socket, so
/// a command in its container finds it.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RunInfo {
    /// The run's pid.
    pub pid: u32,
    /// The application.
    pub app: String,
    /// The project directory.
    pub project: PathBuf,
    /// The directory `muructl run` was started from, which reaches the
    /// run as its project directory does.
    #[serde(default)]
    pub started_from: Option<PathBuf>,
    /// The address the application is served on; empty for a detour.
    pub listen: String,
    /// Whether the run is a detour's, served behind a daemon's edge
    /// (section 13.12).
    #[serde(default)]
    pub detour: bool,
    /// Whether it is a muructl serve's, which discovery finds beside the
    /// development runs of its project (issue 1019).
    #[serde(default)]
    pub serve: bool,
    /// The admin socket.
    pub socket: PathBuf,
    /// The runtime library directories the run uses, which `muructl
    /// cache` leaves while it runs.
    #[serde(default)]
    pub runtime: Vec<PathBuf>,
    /// When the run started, Unix milliseconds, so that of several runs
    /// of one project the newest is reached (issue 714); 0 for a run
    /// that did not say.
    #[serde(default)]
    pub started_unix_ms: u64,
}

impl RunInfo {
    /// Where the run serves, as a sentence says it: `on
    /// http://127.0.0.1:8000`, or `as a detour` for a detour's run.
    pub fn on(&self) -> String {
        if self.detour {
            "as a detour".to_owned()
        } else {
            format!("on http://{}", self.listen)
        }
    }

    /// What a run's registry record says of it, when it is a run reached
    /// through a socket.
    pub fn from_record(record: &muru_controller::registry::Record) -> Option<Self> {
        let detour = record.kind == muru_controller::registry::Kind::Detour;

        // Section 13.12: a detour has no listener of its own.

        let listen = match record.listeners.first() {
            Some(listener) => listener
                .bound
                .clone()
                .unwrap_or_else(|| listener.configured.clone()),
            None if detour => String::new(),
            None => return None,
        };

        Some(Self {
            detour,
            serve: record.kind == muru_controller::registry::Kind::Serve,
            pid: record.pid,
            app: record.app.clone()?,
            project: record.project.clone()?,
            started_from: record.started_from.clone(),
            listen,
            socket: record.admin.socket()?.to_path_buf(),
            runtime: record.runtime.clone(),
            started_unix_ms: record.started_unix_ms,
        })
    }
}

/// A run's or a serve's place on the machine (section 13.8): its
/// instance ID, its entry in the instance registry, and for a run its
/// own directory under the run directory, named by the ID, which holds
/// its admin socket, its pid file and its releases' run directories. All
/// of it is removed when dropped.
pub struct Registration {
    /// The instance's ID, new for every start.
    pub id: muru_controller::registry::InstanceId,
    /// The run's own directory, or none for `muructl serve`, whose socket
    /// sits in the container's run directory.
    directory: Option<PathBuf>,
    /// The run's own directory of regular files, under the user state
    /// location; none for `muructl serve`, and for a run that could not
    /// register, which keeps them with its sockets.
    files: Option<PathBuf>,
    /// The admin socket.
    pub socket: PathBuf,
    /// The registry entry, when it could be written.
    entry: Option<muru_controller::registry::Entry>,
}

/// The listeners a run or serve is configured with, before they are bound.
pub fn configured_listeners(
    http: SocketAddr,
    https: Option<SocketAddr>,
) -> Vec<muru_controller::registry::Listener> {
    std::iter::once((http, false))
        .chain(https.map(|address| (address, true)))
        .map(|(address, tls)| muru_controller::registry::Listener {
            name: if tls { "https" } else { "http" }.to_owned(),
            configured: address.to_string(),
            bound: None,
            tls,
        })
        .collect()
}

impl Registration {
    /// Make a run's own directory under `runtime`, named by a new ID, and
    /// register the run, with the listeners it is configured with.
    pub fn for_run(
        runtime: &Path,
        app: &str,
        project: &Path,
        listeners: Vec<muru_controller::registry::Listener>,
        names: &[String],
    ) -> anyhow::Result<Self> {
        Self::in_runtime(
            muru_controller::registry::Kind::Run,
            runtime,
            app,
            project,
            listeners,
            names,
        )
    }

    /// Make a detour's own directory under `runtime`, as a run's, and
    /// register it as a detour, which has no listener (section 13.12).
    pub fn for_detour(runtime: &Path, app: &str, project: &Path) -> anyhow::Result<Self> {
        Self::in_runtime(
            muru_controller::registry::Kind::Detour,
            runtime,
            app,
            project,
            Vec::new(),
            &[],
        )
    }

    /// A run's or a detour's directory and entry.
    fn in_runtime(
        kind: muru_controller::registry::Kind,
        runtime: &Path,
        app: &str,
        project: &Path,
        listeners: Vec<muru_controller::registry::Listener>,
        names: &[String],
    ) -> anyhow::Result<Self> {
        use std::os::unix::fs::PermissionsExt as _;

        let id = muru_controller::registry::InstanceId::generate();
        std::fs::create_dir_all(runtime)
            .with_context(|| format!("creating {}", runtime.display()))?;
        let directory = runtime.join(format!("run-{}", id.short()));
        std::fs::create_dir(&directory)
            .with_context(|| format!("creating {}", directory.display()))?;

        // The socket admits whoever may enter the directory, which is its
        // owner alone, as the daemon's runtime directory is.

        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))?;

        // Section 13.8 (issue 948): the run's directory under the run
        // directory holds its sockets alone. Its regular files, its pid
        // file and what its hosts keep, are in a directory of the same
        // name under the user state location, which nothing deletes by
        // age. That one is made once the entry is published, so that a
        // directory there always has a live entry naming it, and the
        // ones dead runs left are removed first.

        let files =
            muru_controller::locations::user_run_files().join(format!("run-{}", id.short()));
        sweep_run_files();

        let socket = directory.join("admin.sock");
        let mut record = muru_controller::registry::Record::new(
            id,
            kind,
            muru_controller::client::Endpoint::unix(&socket),
            directory.clone(),
        );
        record.files_dir = Some(files.clone());
        record.app = Some(app.to_owned());
        record.project = Some(project.to_path_buf());
        record.started_from = std::env::current_dir()
            .and_then(|directory| directory.canonicalize())
            .ok();
        record.listeners = listeners;
        record.names = names.to_vec();

        // A run that could not register has no entry to say its files
        // are a live run's, so it keeps them with its sockets.

        let entry = publish(record);
        let files = entry.is_some().then_some(files);

        if let Some(files) = &files {
            std::fs::create_dir_all(files)
                .with_context(|| format!("creating {}", files.display()))?;
            std::fs::set_permissions(files, std::fs::Permissions::from_mode(0o700))?;
        }

        Ok(Self {
            id,
            directory: Some(directory),
            files,
            socket,
            entry,
        })
    }

    /// The admin socket of `muructl serve` at `socket`, in its run
    /// directory (section 13.9), with the file that names the run beside
    /// it, and its registry entry. Only the socket and the file are
    /// removed when dropped, since the directory is the container's
    /// volume.
    pub fn for_serve(
        socket: &Path,
        app: &str,
        project: &Path,
        listeners: Vec<muru_controller::registry::Listener>,
    ) -> anyhow::Result<Self> {
        let id = muru_controller::registry::InstanceId::generate();
        let _ = std::fs::remove_file(socket);
        let run_dir = socket.parent().map(Path::to_path_buf).unwrap_or_default();
        let listen = listeners
            .first()
            .map(|listener| listener.configured.clone())
            .unwrap_or_default();

        // Issue 1019: the directory it was started from finds it, as a
        // run's does, wherever its run directory is.

        let started_from = std::env::current_dir()
            .and_then(|directory| directory.canonicalize())
            .ok();
        let info = RunInfo {
            pid: std::process::id(),
            app: app.to_owned(),
            project: project.to_path_buf(),
            started_from: started_from.clone(),
            listen,
            detour: false,
            serve: true,
            socket: socket.to_path_buf(),
            runtime: Vec::new(),
            started_unix_ms: crate::admin::now_unix_ms(),
        };
        let registration = socket.with_file_name("serve.json");

        // Section 13.9: any user ID with the group may use the serve.

        muru_common::files::write_whole_with_mode(
            &registration,
            serde_json::to_vec(&info)?,
            0o660,
        )?;

        let mut record = muru_controller::registry::Record::new(
            id,
            muru_controller::registry::Kind::Serve,
            muru_controller::client::Endpoint::unix(socket),
            run_dir,
        );
        record.app = Some(app.to_owned());
        record.project = Some(project.to_path_buf());
        record.started_from = started_from;
        record.listeners = listeners;

        Ok(Self {
            id,
            directory: None,
            files: None,
            socket: socket.to_path_buf(),
            entry: publish(record),
        })
    }

    /// The run's own directory, where its sockets and its hosts' go;
    /// none for `muructl serve`.
    pub fn directory(&self) -> Option<&Path> {
        self.directory.as_deref()
    }

    /// The run's own directory of regular files, where its hosts' go;
    /// none for `muructl serve`.
    pub fn files(&self) -> Option<&Path> {
        self.files.as_deref()
    }

    /// The run's registry record as last written, when it has one.
    pub fn record(&self) -> Option<muru_controller::registry::Record> {
        self.entry
            .as_ref()
            .map(muru_controller::registry::Entry::record)
    }

    /// The instance's tag, as its processes' titles carry it (section 2.1).
    pub fn tag(&self) -> String {
        self.entry
            .as_ref()
            .map_or_else(|| self.id.short(), |entry| entry.record().tag())
    }

    /// Write the run's process id to `pid` among its files, as a script
    /// reads it to stop the run (issue 764); the file's path, or none
    /// for `muructl serve` or when it could not be written.
    pub fn write_pid(&self, pid: u32) -> Option<PathBuf> {
        let path = self.files.as_ref()?.join("pid");
        muru_common::files::write_whole(&path, format!("{pid}\n")).ok()?;
        Some(path)
    }

    /// Record the addresses bound and the dashboard, once they are known.
    pub fn served(&self, bound: &[muru_edge::Address], dashboard: Option<SocketAddr>) {
        let Some(entry) = &self.entry else {
            return;
        };

        entry.update(|record| {
            for (listener, address) in record.listeners.iter_mut().zip(bound) {
                listener.bound = Some(address.to_string());
            }

            record.dashboard = dashboard.map(|address| format!("http://{address}/"));
        });
    }

    /// Record another runtime library directory the run uses, when a
    /// rebuild moved it to a different interpreter. Earlier ones stay
    /// listed, since a release may still be draining on them.
    pub fn note_runtime(&self, library: &Path) {
        let Some(entry) = &self.entry else {
            return;
        };

        entry.update(|record| {
            if !record.runtime.iter().any(|known| known == library) {
                record.runtime.push(library.to_path_buf());
            }
        });
    }
}

/// Publish a run's or serve's record, saying so when it cannot be: the
/// instance still serves, but `muructl instance list` cannot see it and
/// commands find it only by its socket.
fn publish(record: muru_controller::registry::Record) -> Option<muru_controller::registry::Entry> {
    let registry = muru_controller::registry::user_registry();

    match muru_controller::registry::Entry::publish(&registry, record) {
        Ok(entry) => Some(entry),
        Err(error) => {
            muru_common::muru_println!(
                "could not register in the instance registry {}: {error}",
                registry.display()
            );
            None
        }
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        drop(self.entry.take());

        if let Some(files) = &self.files {
            let _ = std::fs::remove_dir_all(files);
        }

        match &self.directory {
            Some(directory) => {
                let _ = std::fs::remove_dir_all(directory);
            }
            None => {
                let _ = std::fs::remove_file(&self.socket);
                let _ = std::fs::remove_file(self.socket.with_file_name("serve.json"));
            }
        }
    }
}

/// Remove the directories of regular files that runs which are gone left
/// under the user state location: each `run-ID` there that no live entry
/// of the registry names. A run killed outright removes nothing, and
/// nothing else cleans the state location.
pub fn sweep_run_files() {
    let base = muru_controller::locations::user_run_files();
    let Ok(entries) = std::fs::read_dir(&base) else {
        return;
    };

    let live: Vec<PathBuf> =
        muru_controller::registry::live(&muru_controller::registry::user_registry())
            .into_iter()
            .filter_map(|record| record.files_dir)
            .collect();

    for entry in entries.flatten() {
        let path = entry.path();
        let ours = entry.file_name().to_string_lossy().starts_with("run-");

        if ours && !live.contains(&path) {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

/// The development runs listening now under the run directory `runtime`,
/// from the instance registry: live entries of runs whose own directory
/// is inside it, so a test session's runs under its own run directory
/// are never reached from outside it.
pub fn runs(runtime: &Path) -> Vec<RunInfo> {
    let mut found: Vec<RunInfo> =
        muru_controller::registry::live(&muru_controller::registry::user_registry())
            .iter()
            .filter(|record| {
                matches!(
                    record.kind,
                    muru_controller::registry::Kind::Run | muru_controller::registry::Kind::Detour
                ) && record.run_dir.starts_with(runtime)
            })
            .filter_map(RunInfo::from_record)
            .collect();

    found.sort_by(|a, b| a.listen.cmp(&b.listen));
    found
}

/// Serve the admin protocol on the run's socket until told to stop.
pub async fn serve(
    state: Arc<RunState>,
    shutdown: oneshot::Receiver<()>,
) -> anyhow::Result<impl std::future::Future<Output = anyhow::Result<()>>> {
    let socket = state.socket.clone();
    let _ = std::fs::remove_file(&socket);
    let listener = tokio::net::UnixListener::bind(&socket).map_err(|error| {
        anyhow::anyhow!(
            "cannot listen on the admin socket {}: {error}; a shorter MURU_RUN_DIR may be \
             needed, since socket paths are limited to about a hundred bytes",
            socket.display()
        )
    })?;

    // Whoever may enter its directory may connect: only the owner for a
    // run, the group as well under muructl serve (section 13.9).

    crate::serve::group_writable(&socket, 0o770);
    let incoming = muru_controller::listen::surviving(
        tokio_stream::wrappers::UnixListenerStream::new(listener),
        "the admin socket",
    );
    let service = AdminServer::new(Service { state });

    Ok(async move {
        tonic::transport::Server::builder()
            .add_service(service)
            .serve_with_incoming_shutdown(incoming, async move {
                let _ = shutdown.await;
            })
            .await
            .map_err(anyhow::Error::from)
    })
}

struct Service {
    state: Arc<RunState>,
}

type EventStream = Pin<Box<dyn Stream<Item = Result<pb::Event, Status>> + Send>>;
type LogStream = Pin<Box<dyn Stream<Item = Result<pb::LogLine, Status>> + Send>>;
type CommandStream = Pin<Box<dyn Stream<Item = Result<pb::CommandOutput, Status>> + Send>>;
type DetourStream = Pin<Box<dyn Stream<Item = Result<pb::DetourMessage, Status>> + Send>>;
type RequestBatches = Pin<Box<dyn Stream<Item = Result<pb::RequestBatch, Status>> + Send>>;

/// Open a run's access log file again by name, saying so: the writer
/// thread does it after the lines queued before, which this waits for off
/// the runtime. Nothing happens when the access log goes to no file.
pub async fn reopen_access_log(access_log: Arc<AccessLog>) -> std::io::Result<()> {
    let Some(path) = access_log.file().map(Path::to_path_buf) else {
        return Ok(());
    };

    tokio::task::spawn_blocking(move || access_log.reopen())
        .await
        .map_err(std::io::Error::other)??;

    muru_common::muru_eprintln!("reopened the access log {}", path.display());
    Ok(())
}

impl Service {
    /// What the run's workers say of the requests they have (section
    /// 11.7); nothing when they cannot be asked.
    async fn bookkeeping(&self, app: String, release: String) -> Vec<WorkerReply> {
        if app != self.state.app || release != self.state.release_id() {
            return Vec::new();
        }

        self.state
            .ask(
                muru_controller::in_worker::OPERATION,
                None,
                muru_controller::in_worker::arguments(),
            )
            .await
            .unwrap_or_default()
    }

    /// What a command on the log files gets from a development run.
    fn no_log_files(&self) -> Status {
        Status::failed_precondition(format!(
            "a development run writes no log files: the output of {} goes to the terminal",
            self.state.app
        ))
    }

    /// Why a command that manages the daemon's state is refused here.
    fn needs_the_daemon(&self, what: &str) -> Status {
        Status::failed_precondition(format!(
            "{what} needs the daemon: this is the development run of {} ({}), which has no \
             releases or configuration to manage (muructl daemon start)",
            self.state.app,
            self.state.listeners.join(", ")
        ))
    }

    /// The lines asked for, then those that follow, as a stream the
    /// client can drop at any time.
    fn lines(
        &self,
        app: &str,
        release: &str,
        first: Vec<String>,
        live: Option<broadcast::Receiver<String>>,
    ) -> LogStream {
        let (tx, rx) = mpsc::channel::<Result<pb::LogLine, Status>>(64);
        let app = app.to_owned();
        let release = release.to_owned();
        tokio::spawn(async move {
            let message = |line: String| {
                Ok(pb::LogLine {
                    app: app.clone(),
                    release: release.clone(),
                    line,
                    skipped_bytes: 0,
                })
            };

            for line in first {
                if tx.send(message(line)).await.is_err() {
                    return;
                }
            }

            let Some(mut live) = live else {
                return;
            };

            loop {
                match live.recv().await {
                    Ok(line) => {
                        if tx.send(message(line)).await.is_err() {
                            return;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
        });
        Box::pin(tokio_stream::wrappers::ReceiverStream::new(rx))
    }
}

/// The commands a run does not serve, each saying so. The methods are
/// written as `async_trait` desugars them, since the attribute on the
/// impl runs before this macro expands.
macro_rules! needs_the_daemon {
    ($($name:ident($request:ty) -> $response:ty, $what:literal;)*) => {
        $(
            fn $name<'life0, 'async_trait>(
                &'life0 self,
                _: Request<$request>,
            ) -> Pin<Box<dyn std::future::Future<Output = Result<Response<$response>, Status>> + Send + 'async_trait>>
            where
                'life0: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async move { Err(self.needs_the_daemon($what)) })
            }
        )*
    };
}

/// Why a run, or muructl serve, refuses what only the daemon keeps.
const NO_RUNS: &str = "detached runs and the records of runs are kept by the daemon; \
                       here a command runs while its caller waits";

#[tonic::async_trait]
impl Admin for Service {
    type WatchEventsStream = EventStream;
    type TailLogsStream = LogStream;
    type RunCommandStream = CommandStream;
    type OpenDetourStream = DetourStream;

    async fn open_detour(
        &self,
        _: Request<pb::OpenDetourRequest>,
    ) -> Result<Response<DetourStream>, Status> {
        Err(self.needs_the_daemon("muructl detour run"))
    }

    async fn list_processes(
        &self,
        request: Request<pb::ListProcessesRequest>,
    ) -> Result<Response<pb::Processes>, Status> {
        Ok(Response::new(
            self.state.processes.snapshot(request.into_inner()).await,
        ))
    }

    // Section 13.9: under muructl serve the groups' scaling answers
    // through the admin socket as the daemon's does. A container's count
    // is its configuration, so it is not pinned from inside.

    async fn get_scale_status(
        &self,
        _: Request<pb::GetScaleStatusRequest>,
    ) -> Result<Response<pb::ScaleStatus>, Status> {
        let Some(scaling) = self.state.processes.scaling.get() else {
            return Err(self.needs_the_daemon("muructl scale"));
        };

        let status = scaling.lock().expect("scaling poisoned").status();
        Ok(Response::new(status))
    }

    async fn set_scale(
        &self,
        _: Request<pb::SetScaleRequest>,
    ) -> Result<Response<pb::ScaleStatus>, Status> {
        if self.state.processes.scaling.get().is_none() {
            return Err(self.needs_the_daemon("muructl scale"));
        }

        Err(Status::failed_precondition(
            "muructl scale pin and unpin are not offered under muructl serve: a container's \
             worker count is its configuration, so a different one is a new image or a \
             changed deployment",
        ))
    }

    /// Section 13.17: against a run with a tunnel, a one-time entry
    /// link through the tunnel's gate. A run has no release to preview,
    /// so what a preview asks of one is refused.
    async fn preview_release(
        &self,
        request: Request<pb::PreviewReleaseRequest>,
    ) -> Result<Response<pb::ReleasePreview>, Status> {
        let request = request.into_inner();
        let state = &self.state;

        let Some(tunnel) = &state.tunnel else {
            return Err(Status::failed_precondition(format!(
                "muructl preview needs the daemon, or a development run with a tunnel: this is \
                 the development run of {} ({}), started without --tunnel",
                state.app,
                state.listeners.join(", ")
            )));
        };

        if request.new_secret || !request.host.is_empty() || !request.name.is_empty() {
            return Err(Status::invalid_argument(
                "an entry link to a run's tunnel takes --print, --qr and --valid-for alone",
            ));
        }

        // Issue 1329: an open tunnel gives links when the toolbar is on,
        // which only a browser that entered gets.

        if !tunnel.gives_links() {
            return Err(Status::failed_precondition(format!(
                "the tunnel is open to anyone who has its address{}: it needs no entry link, \
                 and the toolbar, which a link would give, is off",
                tunnel
                    .url()
                    .map(|url| format!(", {url}"))
                    .unwrap_or_default()
            )));
        }

        let valid_for = match request.valid_for_ms {
            0 => crate::run_tunnel::LINK_VALID,
            millis => Duration::from_millis(millis),
        };

        if valid_for > crate::run_tunnel::LINK_VALID_MOST {
            return Err(Status::invalid_argument(
                "an entry link is valid for at most 1h",
            ));
        }

        let (Some(address), Some(url)) = (tunnel.url(), tunnel.link(valid_for)) else {
            return Err(Status::failed_precondition(
                "the tunnel is restarting and has no address for now",
            ));
        };

        Ok(Response::new(pb::ReleasePreview {
            links: vec![pb::PreviewLink {
                url,
                name: address.trim_start_matches("https://").to_owned(),
                address,
                bound: String::new(),
            }],
            header: String::new(),
            others: 0,
            unreachable: String::new(),
            app: state.app.clone(),
            release: state.release_named(),
            valid_for_ms: valid_for.as_millis() as u64,
        }))
    }

    async fn get_status(
        &self,
        _: Request<pb::GetStatusRequest>,
    ) -> Result<Response<pb::Status>, Status> {
        let state = &self.state;

        // Issue 1258: the file systems its directories are on, asked
        // now, off the runtime. A run has no threshold of its own, so
        // one is low under the daemon's default.

        let dirs = state.system.dirs.clone();
        let file_systems = tokio::task::spawn_blocking(move || {
            muru_controller::filesystems::systems(
                &dirs,
                &muru_controller::filesystems::Threshold::default(),
            )
        })
        .await
        .map_err(|error| Status::internal(error.to_string()))?;

        Ok(Response::new(pb::Status {
            tunnels: state
                .named_tunnel
                .iter()
                .map(|tunnel| tunnel.lock().expect("tunnel poisoned").clone())
                .collect(),
            file_systems,
            tunnel: state.tunnel.as_ref().map(|tunnel| tunnel.status()),
            caps: state.caps.clone(),
            max_queued_requests: Some(muru_edge::queue::edge().limit() as u64),
            services: Vec::new(),
            budget_memory: None,
            budget_memory_from: String::new(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            pid: std::process::id(),
            instance_id: state.instance_id.clone(),
            hostname: muru_controller::processes::hostname(),
            name: String::new(),
            state_dir: String::new(),
            run_dir: state.run_dir.display().to_string(),
            socket: state.socket.display().to_string(),
            listeners: state.listeners.clone(),
            started_unix_ms: state.started_unix_ms,
            app_count: 1,
            release_count: 1,
            snapshot_version: 0,
            edge_pid: std::process::id(),
            metrics: state
                .dashboard
                .map(|address| address.to_string())
                .unwrap_or_default(),
            websockets: state.access_log.websockets().len() as u32,
            dashboard: state
                .dashboard
                .map(|address| address.to_string())
                .unwrap_or_default(),
            budget: String::new(),
            kind: "run".to_owned(),
            app: state.app.clone(),
            release: state.release_named(),
            project: state.project.display().to_string(),
            no_host: String::new(),
            config: String::new(),
            log_dir: String::new(),
            cache_dir: String::new(),
            limits: state
                .processes
                .limits
                .lock()
                .expect("limits report poisoned")
                .clone(),
            start_flags: Vec::new(),
        }))
    }

    /// Issue 849: the run's data directory, by the run's application or
    /// none named.
    async fn get_app_data(
        &self,
        request: Request<pb::GetAppDataRequest>,
    ) -> Result<Response<pb::AppData>, Status> {
        let request = request.into_inner();
        let state = &self.state;
        state.target(&request.app, "").map_err(Status::not_found)?;

        let app = state.app.clone();
        let dirs = state.places.data.clone();
        let spool = state.spool.clone();
        let uid = muru_controller::host::Identity::current_uid();

        let answer = tokio::task::spawn_blocking(move || {
            muru_controller::places::describe(
                &app,
                dirs.as_ref(),
                "muructl serve was given no data directory; --data-dir or MURU_SERVE_DATA_DIR \
                 names one",
                uid,
                spool.as_deref(),
                request.sizes,
            )
        })
        .await
        .map_err(|error| Status::internal(error.to_string()))?;

        Ok(Response::new(answer))
    }

    async fn tail_logs(
        &self,
        request: Request<pb::TailLogsRequest>,
    ) -> Result<Response<LogStream>, Status> {
        let request = request.into_inner();
        let state = &self.state;
        let lines = request.lines as usize;

        if request.edge || request.daemon {
            return Err(Status::failed_precondition(
                "the edge's and the daemon's own logs are the daemon's: a development run and \
                 muructl serve write no log files",
            ));
        }

        // The lines are read after subscribing, so none is missed between
        // the two; the ring and the stream are both in memory, since a
        // run writes no log files (section 13.8).

        // Section 9.17: a service's lines are the last this process kept,
        // since they go to standard output and no file.

        if !request.service.is_empty() {
            let kept = state.services.lock().await.lines(&request.service, lines);

            let Some(kept) = kept else {
                return Err(Status::not_found(format!(
                    "there is no service named {}",
                    request.service
                )));
            };

            return Ok(Response::new(self.lines("", "", kept, None)));
        }

        if request.access {
            let live = request.follow.then(|| state.access_log.subscribe());
            let first = state.access_log.recent_lines(lines);
            return Ok(Response::new(self.lines("", "", first, live)));
        }

        // A run serves one application, so none named is that one, as
        // for the debug commands (issue 375).

        let release = state
            .target(&request.app, &request.release)
            .map_err(Status::not_found)?;
        let live = request.follow.then(|| state.logs.subscribe());
        let first = state.logs.recent(lines);
        Ok(Response::new(self.lines(&state.app, &release, first, live)))
    }

    /// Section 9.17: the project's services this run supervises.
    async fn list_services(
        &self,
        request: Request<pb::ListServicesRequest>,
    ) -> Result<Response<pb::ListServicesResponse>, Status> {
        let request = request.into_inner();
        let owners = muru_controller::deployments::Owners::new();
        let services: Vec<pb::ServiceStatus> = self
            .state
            .services
            .lock()
            .await
            .statuses()
            .iter()
            .filter(|status| request.names.is_empty() || request.names.contains(&status.name))
            .map(|status| pb::ServiceStatus {
                deployment: String::new(),
                ..muru_controller::api::service_status(status, &owners)
            })
            .collect();
        let missing = request
            .names
            .iter()
            .filter(|name| !services.iter().any(|service| &service.name == *name))
            .cloned()
            .collect();

        Ok(Response::new(pb::ListServicesResponse {
            services,
            missing,
        }))
    }

    /// Section 13.18: a tunnel's agent is started again by hand under
    /// the daemon alone, and each of the others says why it has no need
    /// of it.
    async fn restart_tunnel(
        &self,
        _: Request<pb::RestartTunnelRequest>,
    ) -> Result<Response<pb::RestartTunnelResponse>, Status> {
        let why = if self.state.named_tunnel.is_some() {
            "muructl tunnel restart is for a daemon's tunnel listener: under muructl serve the \
             container is replaced to give its tunnel another token, and its agent reads the \
             token again whenever it is started after an exit"
        } else {
            "muructl tunnel restart is for a daemon's tunnel listener: there is no named \
             tunnel here, and a development run's quick tunnel has no token to change and \
             would come back under another address"
        };

        Err(Status::failed_precondition(why))
    }

    /// Section 9.17: start, stop, restart or signal one of them. Nothing
    /// is kept: a service stopped here is started with the next run.
    async fn act_on_service(
        &self,
        request: Request<pb::ActOnServiceRequest>,
    ) -> Result<Response<pb::ActOnServiceResponse>, Status> {
        let request = request.into_inner();
        let action = muru_controller::services::Action::parse(
            &request.action,
            request.timeout_ms.map(Duration::from_millis),
            request.kill,
            request.rolling,
            &request.signal,
        )
        .map_err(Status::invalid_argument)?;
        let owners = muru_controller::deployments::Owners::new();
        let mut services = self.state.services.lock().await;
        let service = services.service(&request.name).map_err(Status::not_found)?;
        let touched = service
            .act(request.index, action)
            .map_err(Status::failed_precondition)?;

        let status = service.status();

        Ok(Response::new(pb::ActOnServiceResponse {
            name: request.name,
            instances: touched
                .into_iter()
                .map(|(index, pid)| pb::ServiceTouched { index, pid })
                .collect(),
            service: Some(pb::ServiceStatus {
                deployment: String::new(),
                ..muru_controller::api::service_status(&status, &owners)
            }),
        }))
    }

    /// Section 9.12: a command of the project, declared or one-off, run
    /// with what the application is served with. Its output joins the
    /// run's own, and an exclusive command runs one at a time here.
    async fn run_command(
        &self,
        request: Request<pb::RunCommandRequest>,
    ) -> Result<Response<CommandStream>, Status> {
        let request = request.into_inner();

        if request.detach {
            return Err(Status::failed_precondition(NO_RUNS));
        }

        let state = &self.state;
        let release = state
            .target(&request.app, &request.release)
            .map_err(Status::not_found)?;
        let stop_timeout = muru_controller::commands::requested_stop_timeout(&request);
        let command = muru_controller::commands::CommandRequest::from_message(request)
            .map_err(Status::invalid_argument)?;

        let output = crate::project_commands::run(
            &state.command_context(release),
            command,
            stop_timeout,
            Arc::new(crate::project_commands::Printed {
                logs: state.logs.clone(),
            }),
            &state.commands,
        )
        .map_err(Status::failed_precondition)?;
        let stream =
            tokio_stream::StreamExt::map(tokio_stream::wrappers::ReceiverStream::new(output), Ok);
        Ok(Response::new(Box::pin(stream)))
    }

    async fn list_conditions(
        &self,
        _request: Request<pb::ListConditionsRequest>,
    ) -> Result<Response<pb::ListConditionsResponse>, Status> {
        Err(Status::failed_precondition(
            "conditions are evaluated by the daemon; a run has none",
        ))
    }

    async fn list_command_runs(
        &self,
        _request: Request<pb::ListCommandRunsRequest>,
    ) -> Result<Response<pb::ListCommandRunsResponse>, Status> {
        Err(Status::failed_precondition(NO_RUNS))
    }

    async fn get_command_run(
        &self,
        _request: Request<pb::GetCommandRunRequest>,
    ) -> Result<Response<pb::CommandRunRecord>, Status> {
        Err(Status::failed_precondition(NO_RUNS))
    }

    type TailCommandRunStream = LogStream;

    async fn tail_command_run(
        &self,
        _request: Request<pb::TailCommandRunRequest>,
    ) -> Result<Response<LogStream>, Status> {
        Err(Status::failed_precondition(NO_RUNS))
    }

    async fn stop_command_run(
        &self,
        _request: Request<pb::StopCommandRunRequest>,
    ) -> Result<Response<pb::CommandRunRecord>, Status> {
        Err(Status::failed_precondition(NO_RUNS))
    }

    /// The commands the project declares, as its file has them now. A
    /// run keeps no record of a command's last run.
    async fn list_commands(
        &self,
        request: Request<pb::ListCommandsRequest>,
    ) -> Result<Response<pb::ListCommandsResponse>, Status> {
        let request = request.into_inner();
        let state = &self.state;
        let release = state
            .target(&request.app, &request.release)
            .map_err(Status::not_found)?;
        let commands = crate::project_commands::declared(&state.project)
            .map_err(Status::failed_precondition)?;

        Ok(Response::new(pb::ListCommandsResponse {
            app: state.app.clone(),
            release,
            commands: commands
                .iter()
                .map(|command| muru_controller::commands::info(command, None))
                .collect(),
        }))
    }

    /// Section 11.3: a run's only file is the access log, when
    /// --access-log-file names one, which is opened again by name as the
    /// edge process does it, off the runtime.
    async fn reopen_logs(
        &self,
        request: Request<pb::ReopenLogsRequest>,
    ) -> Result<Response<pb::ReopenLogsResponse>, Status> {
        let Some(path) = self.state.access_log.file().map(Path::to_path_buf) else {
            return Err(Status::failed_precondition(format!(
                "a development run sends the output of {} to the terminal, and no access log \
                 file is set (--access-log-file), so there is nothing to reopen",
                self.state.app
            )));
        };

        if request.into_inner().workers {
            return Err(Status::failed_precondition(
                "--workers is for a daemon's releases: under a development run, send SIGUSR1 \
                 to a worker to run its on_reopen_logs hook",
            ));
        }

        reopen_access_log(Arc::clone(&self.state.access_log))
            .await
            .map_err(|error| Status::internal(format!("reopening {}: {error}", path.display())))?;

        Ok(Response::new(pb::ReopenLogsResponse {
            edge: true,
            hosts: 0,
        }))
    }

    async fn truncate_logs(
        &self,
        _: Request<pb::TruncateLogsRequest>,
    ) -> Result<Response<pb::TruncateLogsResponse>, Status> {
        Err(self.no_log_files())
    }

    async fn rotate_logs(
        &self,
        _: Request<pb::RotateLogsRequest>,
    ) -> Result<Response<pb::RotateLogsResponse>, Status> {
        Err(self.no_log_files())
    }

    async fn prune_logs(
        &self,
        _: Request<pb::PruneLogsRequest>,
    ) -> Result<Response<pb::PruneLogsResponse>, Status> {
        Err(self.no_log_files())
    }

    async fn list_logs(
        &self,
        _: Request<pb::ListLogsRequest>,
    ) -> Result<Response<pb::ListLogsResponse>, Status> {
        Err(self.no_log_files())
    }

    async fn get_metrics(
        &self,
        _: Request<pb::GetMetricsRequest>,
    ) -> Result<Response<pb::MetricsText>, Status> {
        let state = &self.state;
        Ok(Response::new(pb::MetricsText {
            text: metrics_text(
                &state.pools,
                &state.access_log,
                &state.connections,
                &state.system,
                &state.processes,
            )
            .await,
        }))
    }

    async fn get_history(
        &self,
        request: Request<pb::GetHistoryRequest>,
    ) -> Result<Response<pb::History>, Status> {
        muru_controller::history::answer(&self.state.history, &request.into_inner())
            .map(Response::new)
    }

    type WatchRequestsStream = RequestBatches;

    async fn watch_requests(
        &self,
        request: Request<pb::WatchRequestsRequest>,
    ) -> Result<Response<Self::WatchRequestsStream>, Status> {
        use futures::StreamExt as _;

        // One application is served, so a reader that names none asks for
        // its requests, and may name its filters.

        let watch =
            muru_edge::finished::Watch::parse_for(&request.into_inner(), Some(&self.state.app))
                .map_err(Status::invalid_argument)?;

        watch
            .refuse_strict(&self.state.access_log.defined())
            .map_err(Status::failed_precondition)?;

        let batches = muru_edge::finished::watch(&self.state.access_log, watch);

        Ok(Response::new(Box::pin(batches.map(Ok))))
    }

    async fn list_request_filters(
        &self,
        request: Request<pb::ListRequestFiltersRequest>,
    ) -> Result<Response<pb::ListRequestFiltersResponse>, Status> {
        let app = request.into_inner().app;

        if !app.is_empty() && app != self.state.app {
            return Err(Status::not_found(format!(
                "no application named {app}; this run serves {}",
                self.state.app
            )));
        }

        Ok(Response::new(self.state.filters.filters().listed(&app)))
    }

    type WatchHistoryStream = muru_controller::history::PointStream;

    async fn watch_history(
        &self,
        request: Request<pb::WatchHistoryRequest>,
    ) -> Result<Response<Self::WatchHistoryStream>, Status> {
        Ok(Response::new(muru_controller::history::watch(
            Arc::clone(&self.state.history),
            &request.into_inner(),
        )))
    }

    async fn list_web_sockets(
        &self,
        request: Request<pb::ListWebSocketsRequest>,
    ) -> Result<Response<pb::WebSocketList>, Status> {
        let request = request.into_inner();
        let report = muru_edge::endpoints::report(
            &self.state.access_log,
            &request.app,
            request.limit as usize,
        );
        let mut list = muru_edge::endpoints::admin_list(report);

        if request.detail {
            muru_controller::in_worker::of_websockets(&mut list, |app, release| {
                self.bookkeeping(app, release)
            })
            .await;
        }

        Ok(Response::new(list))
    }

    async fn list_requests(
        &self,
        request: Request<pb::ListRequestsRequest>,
    ) -> Result<Response<pb::RequestList>, Status> {
        let request = request.into_inner();
        let report = muru_edge::requests::report(
            &self.state.access_log,
            &self.state.pools.current(),
            &request.app,
            request.limit as usize,
        );
        let mut list = muru_edge::requests::admin_list(report);

        if request.detail {
            muru_controller::in_worker::of_requests(&mut list, |app, release| {
                self.bookkeeping(app, release)
            })
            .await;
        }

        Ok(Response::new(list))
    }

    async fn get_request(
        &self,
        request: Request<pb::GetRequestRequest>,
    ) -> Result<Response<pb::RequestRecord>, Status> {
        let request_id = request.into_inner().request_id;

        let Some(recorder) = &self.state.recorder else {
            return Err(Status::failed_precondition(format!(
                "this {} of {} keeps no request records: only muructl run in development \
                 mode does",
                if self.state.processes.mode == "serve" {
                    "muructl serve"
                } else {
                    "run with --public"
                },
                self.state.app
            )));
        };

        recorder.get(&request_id).map(Response::new).ok_or_else(|| {
            Status::not_found(format!(
                "request {request_id} is no longer kept: the run keeps the records of its last \
                 {} requests",
                muru_edge::recorder::CAPACITY
            ))
        })
    }

    async fn debug(
        &self,
        request: Request<pb::DebugRequest>,
    ) -> Result<Response<pb::DebugResponse>, Status> {
        let request = request.into_inner();
        muru_controller::api::refuse_host_request(&request.op).map_err(Status::invalid_argument)?;
        let imports = request.op == "imports";

        // Section 6.18: an earlier load's import report is kept too, under
        // the release that loaded, though its workers are gone.

        if imports
            && !request.release.is_empty()
            && (request.app.is_empty() || request.app == self.state.app)
            && request.release != self.state.release_id()
            && let Some(host_json) = self.state.imports.of(&request.release)
        {
            return Ok(Response::new(pb::DebugResponse {
                workers: Vec::new(),
                release: request.release,
                host_json,
                ..pb::DebugResponse::default()
            }));
        }

        let release = self
            .state
            .target(&request.app, &request.release)
            .map_err(Status::not_found)?;

        let args: serde_json::Value = if request.args_json.trim().is_empty() {
            serde_json::json!({})
        } else {
            serde_json::from_str(&request.args_json)
                .map_err(|error| Status::invalid_argument(format!("args: {error}")))?
        };

        // Section 13.1: exec and a debugger session need no debug_exec
        // here, since the person at the terminal started the workers.

        let answered = self
            .state
            .ask(
                &request.op,
                request
                    .worker
                    .map(|index| WorkerName::new(&request.group, index)),
                args,
            )
            .await;

        // The host's import report stands without a worker to ask.

        let answered = match answered {
            Err(_) if imports && request.worker.is_none() => Vec::new(),
            answered => answered.map_err(Status::failed_precondition)?,
        };

        let host_json = if imports {
            self.state.imports.of(&release).unwrap_or_default()
        } else {
            String::new()
        };

        // Issue 1054: inspect leads with the run's places and vars.

        let named = match request.op.as_str() {
            "inspect" => self.state.named.clone(),
            _ => muru_controller::places::Listing::default(),
        };

        Ok(Response::new(pb::DebugResponse {
            places: named.places,
            vars: named.vars,
            named_error: named.error,
            workers: answered
                .into_iter()
                .map(|reply| pb::WorkerDebug {
                    index: reply.index,
                    group: reply.group,
                    pid: reply.pid,
                    ok: reply.ok,
                    error: reply.error,
                    result_json: reply.result_json,
                })
                .collect(),
            release,
            host_json,
        }))
    }

    /// A bundle being made of the run, which the daemon records as an
    /// event and the run prints, as it does the debug operations.
    async fn note_bundle(
        &self,
        request: Request<pb::NoteBundleRequest>,
    ) -> Result<Response<pb::NoteBundleResponse>, Status> {
        let request = request.into_inner();
        self.state
            .target(&request.app, &request.release)
            .map_err(Status::not_found)?;
        let (_, message) = muru_controller::diagnostics::bundle_event(&request);
        muru_common::muru_println!("debug.bundle: {message}");
        Ok(Response::new(pb::NoteBundleResponse {}))
    }

    /// The settings the run serves with, each with where it came from,
    /// as the daemon gives a release's with the effective configuration
    /// (section 3.3). A run has no desired state, so nothing else of the
    /// configuration is answered for.
    async fn export_config(
        &self,
        request: Request<pb::ExportConfigRequest>,
    ) -> Result<Response<pb::ExportConfigResponse>, Status> {
        let request = request.into_inner();
        let state = &self.state;

        if !request.effective {
            return Err(self.needs_the_daemon("muructl config"));
        }

        let release = state.target(&request.app, "").map_err(Status::not_found)?;

        Ok(Response::new(pb::ExportConfigResponse {
            document: String::new(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            node: muru_controller::config::hostname(),
            time_unix_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_millis() as u64),
            state_version: 0,
            attributions: Vec::new(),
            layers: state
                .settings
                .read()
                .expect("settings poisoned")
                .layers(&format!("{}@{release}", state.app)),
        }))
    }

    async fn list_events(
        &self,
        request: Request<pb::ListEventsRequest>,
    ) -> Result<Response<pb::ListEventsResponse>, Status> {
        let request = request.into_inner();

        let limit = if request.limit == 0 {
            100
        } else {
            request.limit as usize
        };

        let filter = EventFilter::from_request(request.filter).map_err(Status::invalid_argument)?;

        let events = if request.last > 0 {
            self.state
                .events
                .latest(request.after, request.last as usize, &filter)
        } else {
            self.state.events.after(request.after, limit, &filter)
        };

        // A reader that asks for a period starting before the oldest kept
        // is told which have gone, as the daemon tells one.

        let (past_retention_first, past_retention_last) = match request.after {
            0 => filter
                .removed_since(self.state.events.oldest())
                .unwrap_or((0, 0)),
            _ => (0, 0),
        };

        Ok(Response::new(pb::ListEventsResponse {
            events,
            past_retention_first,
            past_retention_last,
        }))
    }

    async fn watch_events(
        &self,
        request: Request<pb::WatchEventsRequest>,
    ) -> Result<Response<EventStream>, Status> {
        let request = request.into_inner();
        let filter = EventFilter::from_request(request.filter).map_err(Status::invalid_argument)?;
        let state = Arc::clone(&self.state);

        // Subscribe first, then read what is kept, so nothing between the
        // two is missed; an event in both is sent once, by its sequence.
        // With a count, what is kept starts at the newest that many.

        let live = state.events.subscribe();

        let kept = match request.last {
            0 => state.events.after(request.after, RunEvents::KEPT, &filter),
            last => state.events.latest(request.after, last as usize, &filter),
        };

        // A watcher that falls behind the live events reads the ring again
        // from the last it was sent.

        let feed = (state, live, request.after, VecDeque::from(kept), filter);
        let stream = futures::stream::unfold(
            feed,
            |(state, mut live, mut after, mut pending, filter)| async move {
                loop {
                    if let Some(event) = pending.pop_front() {
                        after = event.sequence;
                        return Some((Ok(event), (state, live, after, pending, filter)));
                    }

                    match live.recv().await {
                        Ok(event) if event.sequence > after => {
                            after = event.sequence;

                            if lets_through(&filter, &event) {
                                return Some((Ok(event), (state, live, after, pending, filter)));
                            }
                        }
                        Ok(_) => {}
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            pending.extend(state.events.after(after, RunEvents::KEPT, &filter));
                        }
                        Err(broadcast::error::RecvError::Closed) => return None,
                    }
                }
            },
        );
        let stream: EventStream = Box::pin(stream);
        Ok(Response::new(stream))
    }

    /// Every worker of the run's release replaced in turn by its host,
    /// as the daemon's call does.
    async fn restart_release(
        &self,
        request: Request<pb::RestartReleaseRequest>,
    ) -> Result<Response<pb::RestartReleaseResponse>, Status> {
        let request = request.into_inner();
        let release = self
            .state
            .target(&request.app, &request.release)
            .map_err(Status::not_found)?;
        let marked = self
            .state
            .ask(
                "restart_all",
                None,
                serde_json::json!({ "group": request.group }),
            )
            .await
            .map_err(Status::failed_precondition)?;

        if request.wait && !marked.is_empty() {
            let deadline = tokio::time::Instant::now()
                + muru_controller::api::restart_wait(request.wait_timeout_ms);

            while restart_under_way().is_some() && tokio::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }

        Ok(Response::new(pb::RestartReleaseResponse {
            app: self.state.app.clone(),
            release,
            workers: marked.into_iter().map(marked_worker).collect(),
            restart: restart_under_way(),
            instances: false,
        }))
    }

    async fn cancel_restart(
        &self,
        request: Request<pb::CancelRestartRequest>,
    ) -> Result<Response<pb::RestartReleaseResponse>, Status> {
        let request = request.into_inner();
        let release = self
            .state
            .target(&request.app, &request.release)
            .map_err(Status::not_found)?;
        let left = self
            .state
            .ask("restart_cancel", None, serde_json::json!({}))
            .await
            .map_err(Status::failed_precondition)?;

        Ok(Response::new(pb::RestartReleaseResponse {
            app: self.state.app.clone(),
            release,
            workers: left.into_iter().map(marked_worker).collect(),
            restart: restart_under_way(),
            instances: false,
        }))
    }

    needs_the_daemon! {
        list_apps(pb::ListAppsRequest) -> pb::ListAppsResponse, "muructl app";
        get_app(pb::GetAppRequest) -> pb::App, "muructl app";
        remove_app(pb::RemoveAppRequest) -> pb::RemoveReleasesResponse, "muructl app remove";
        set_app_settings(pb::SetAppSettingsRequest) -> pb::AppSettings, "muructl app set";
        deploy(pb::DeployRequest) -> pb::Release, "muructl deploy";
        plan_deploy(pb::DeployRequest) -> pb::DeployPlan, "muructl deploy";
        list_releases(pb::ListReleasesRequest) -> pb::ListReleasesResponse, "muructl release";
        get_release(pb::GetReleaseRequest) -> pb::Release, "muructl release";
        wait_release(pb::WaitReleaseRequest) -> pb::Release, "muructl release wait";
        rollback(pb::RollbackRequest) -> pb::Release, "muructl rollback";
        drain_release(pb::DrainReleaseRequest) -> pb::Release, "muructl drain";
        list_cache(pb::ListCacheRequest) -> pb::ListCacheResponse, "muructl cache";
        store_source(tonic::Streaming<pb::StoreSourceRequest>) -> pb::StoredSource, "muructl deploy --snapshot";
        list_stored_sources(pb::ListStoredSourcesRequest) -> pb::ListStoredSourcesResponse, "muructl source stored";
        list_certificates(pb::ListCertificatesRequest) -> pb::ListCertificatesResponse, "muructl cert";
        put_certificate(pb::PutCertificateRequest) -> pb::PutCertificateResponse, "muructl cert";
        set_secret(pb::SetSecretRequest) -> pb::Secret, "muructl secret";
        remove_secret(pb::RemoveSecretRequest) -> pb::Secret, "muructl secret";
        list_secrets(pb::ListSecretsRequest) -> pb::ListSecretsResponse, "muructl secret";
        remove_certificate(pb::RemoveCertificateRequest) -> pb::RemoveCertificateResponse, "muructl cert remove";
        prune_cache(pb::PruneCacheRequest) -> pb::RemoveCacheResponse, "muructl cache prune";
        clear_cache(pb::ClearCacheRequest) -> pb::RemoveCacheResponse, "muructl cache clear";
        prune_releases(pb::PruneReleasesRequest) -> pb::RemoveReleasesResponse, "muructl release prune";
        remove_release(pb::RemoveReleaseRequest) -> pb::RemoveReleasesResponse, "muructl release remove";
        start_rollout(pb::StartRolloutRequest) -> pb::Rollout, "muructl rollout";
        get_rollout(pb::GetRolloutRequest) -> pb::Rollout, "muructl rollout";
        list_rollouts(pb::ListRolloutsRequest) -> pb::ListRolloutsResponse, "muructl rollout";
        pause_rollout(pb::RolloutControlRequest) -> pb::Rollout, "muructl rollout";
        resume_rollout(pb::RolloutControlRequest) -> pb::Rollout, "muructl rollout";
        promote_rollout(pb::RolloutControlRequest) -> pb::Rollout, "muructl rollout";
        abort_rollout(pb::RolloutControlRequest) -> pb::Rollout, "muructl rollout";
        promote_release(pb::PromoteReleaseRequest) -> pb::Release, "muructl rollout";
        set_maintenance(pb::SetMaintenanceRequest) -> pb::MaintenanceStatus, "muructl maintenance";
        probe(pb::ProbeRequest) -> pb::ProbeAnswer, "muructl probe";
        dashboard_login(pb::DashboardLoginRequest) -> pb::DashboardLoginLink, "muructl dashboard";
        application_urls(pb::ApplicationUrlsRequest) -> pb::ApplicationUrlsResponse, "muructl open APP";
        shutdown(pb::ShutdownRequest) -> pb::ShutdownResponse, "muructl daemon stop";
        list_hosts(pb::ListHostsRequest) -> pb::ListHostsResponse, "muructl host";
        list_routes(pb::ListRoutesRequest) -> pb::ListRoutesResponse, "muructl route";
        list_upstreams(pb::ListUpstreamsRequest) -> pb::ListUpstreamsResponse, "muructl upstream";
        apply_config(pb::ApplyConfigRequest) -> pb::ConfigReport, "muructl apply";
        diff_config(pb::DiffConfigRequest) -> pb::ConfigReport, "muructl deployment diff";
        list_deployments(pb::ListDeploymentsRequest) -> pb::ListDeploymentsResponse, "muructl deployment list";
        reload_config(pb::ReloadConfigRequest) -> pb::ReloadConfigResponse, "muructl daemon reload";
        plan_reload(pb::PlanReloadRequest) -> pb::PlanReloadResponse, "muructl daemon config check";
        upgrade_daemon(pb::UpgradeDaemonRequest) -> pb::UpgradeDaemonResponse, "muructl daemon upgrade";
        restart_daemon(pb::RestartDaemonRequest) -> pb::RestartDaemonResponse, "muructl daemon restart";
        list_overlays(pb::ListOverlaysRequest) -> pb::ListOverlaysResponse, "muructl overlay";
        control_overlay(pb::ControlOverlayRequest) -> pb::ControlOverlayResponse, "muructl overlay";
        preview_overlay(pb::PreviewOverlayRequest) -> pb::PreviewOverlayResponse, "muructl overlay";
        list_detours(pb::ListDetoursRequest) -> pb::ListDetoursResponse, "muructl detour";
        set_detour_traffic(pb::SetDetourTrafficRequest) -> pb::Detour, "muructl detour traffic";
    }
}

#[cfg(test)]
mod tests {
    use super::{EventFilter, RunEvents};

    #[tokio::test]
    async fn the_system_samples_have_file_systems_and_a_cgroup_only_with_a_report() {
        // Issue 1261: a development run has no limits report, so its
        // metrics carry the file systems alone.

        let dir = tempfile::tempdir().expect("a directory");
        let dirs = vec![muru_controller::filesystems::Dir::new("run", dir.path())];
        let system = super::SystemSamples::new(dirs, Default::default(), Default::default());
        let text = system.text().await;
        assert!(text.contains("\nmuru_filesystem_size_bytes{"), "{text}");
        assert!(text.contains("dirs=\"run\"} "), "{text}");
        assert!(!text.contains("muru_cgroup_"), "{text}");

        // A serve's memory check fills the report: the cgroup's figures
        // are then given as it last read them.

        *system.limits().lock().expect("limits") = Some(super::pb::CgroupLimits {
            memory_max: 1 << 30,
            memory_used: 1 << 20,
            headroom: 128 << 20,
            ..Default::default()
        });
        let text = system.text().await;
        assert!(
            text.contains("\nmuru_cgroup_memory_max_bytes 1073741824\n"),
            "{text}"
        );
        assert!(
            text.contains("\nmuru_cgroup_memory_headroom_bytes 134217728\n"),
            "{text}"
        );

        // Issue 1323: the limit less the headroom is what a scale-out
        // is admitted against.

        assert!(
            text.contains("\nmuru_budget_memory_bytes 939524096\n"),
            "{text}"
        );
        assert!(!text.contains("muru_cgroup_cpu_quota"), "{text}");
    }

    /// A worker that has reported a figure for every family a worker
    /// gives.
    fn reporting_worker() -> muru_controller::host::WorkerStatus {
        let observed = vec![1; muru_proto::worker::v1::SIGNAL_BOUNDS_US.len() + 1];

        muru_controller::host::WorkerStatus {
            requests: 9,
            in_flight: 1,
            modules: 3,
            modules_us: 40,
            load_us: 50,
            sync_pools: vec![("loop".to_owned(), 1, 8)],
            rss: Some(3 << 20),
            cpu_ms: Some(70),
            gil_wait: observed.clone(),
            loop_lag: observed.clone(),
            handoff_wait: observed.clone(),
            threads_held_us: Some(90_000),
            request_cpu_us: Some(60_000),
            loop_waiting: Some(0),
            loop_waiting_max: Some(2),
            gc: vec![muru_controller::host::GcGeneration {
                generation: "2".to_owned(),
                collections: 1,
                nanos: 10,
                collected: 4,
                busy: 0,
                waited: 0,
                idle: observed.clone(),
                idle_us: 5,
                busy_pauses: observed,
                busy_us: 5,
            }],
            ..Default::default()
        }
    }

    #[test]
    fn a_run_gives_the_families_the_daemon_gives_of_a_release_but_those_its_mode_lacks() {
        use std::collections::BTreeSet;

        use muru_controller::samples::{Release, ReleaseCounts};
        use muru_edge::metrics::{FAMILIES, Mode, Sample, exported, family_of};

        // Issue 1325: the same release, as the daemon holds one and as
        // a run is told of one by its host.

        let (app, release) = ("families", "r1");
        let workers = [reporting_worker()];
        let ready = vec![("default".to_owned(), 1)];
        let scalers = [muru_controller::scaling::GroupScaling::new(
            "default",
            Default::default(),
            1,
            None,
        )];

        let mut counts = ReleaseCounts {
            load_ms: Some(120),
            output_dropped: Some(2),
            ..ReleaseCounts::default()
        };
        counts.swaps_waiting.insert("default".to_owned(), 1);
        counts.count_event("worker.recycled", "", "max_requests");
        counts.count_event("worker.exited", "", "crashed");

        let daemon = muru_controller::samples::release_samples(
            &Release {
                app,
                release,
                ready: &ready,
                workers: &workers,
                counts: &counts,
                scalers: &scalers,
            },
            std::time::Instant::now(),
        );

        super::set_worker_statuses(app, release, &workers);
        super::set_release_load(app, release, 120);
        super::set_output_dropped(app, release, 2);
        super::set_swaps_waiting(app, release, counts.swaps_waiting.clone());
        super::count_worker_event(app, release, "worker.recycled", "", "max_requests");
        super::count_worker_event(app, release, "worker.exited", "", "crashed");

        // A development run has no autoscaler, and a serve has its own.

        let told = |scaled: Option<super::Scaled<'_>>| -> Vec<Sample> {
            let ready = super::Ready::from([((app.to_owned(), release.to_owned()), ready.clone())]);

            super::release_samples(&ready, scaled)
                .into_iter()
                .filter(|sample| sample.labels.contains(&("app".to_owned(), app.to_owned())))
                .collect()
        };
        let scaled = Some(((app, release), &scalers[..]));

        let families = |samples: &[Sample]| -> BTreeSet<&'static str> {
            samples
                .iter()
                .map(|sample| family_of(sample).expect("a family").name)
                .collect()
        };
        let all = families(&daemon);

        // The fixture leaves out no family the builders give of a
        // release: every one with these labels and nothing but them.

        for name in [
            "muru_workers_ready",
            "muru_workers_desired",
            "muru_worker_requests_in_flight",
            "muru_worker_sync_threads",
            "muru_worker_memory_bytes",
            "muru_gc_pause_seconds",
            "muru_worker_exits_total",
            "muru_app_output_dropped_total",
        ] {
            assert!(all.contains(name), "{name} is not among {all:?}");
        }

        // A mode gives each of them but those the table of families
        // says it does not export, which are the only exceptions.

        for (mode, told) in [(Mode::Run, told(None)), (Mode::Serve, told(scaled))] {
            let expected: BTreeSet<&str> = FAMILIES
                .iter()
                .filter(|family| family.modes.has(mode) && all.contains(family.name))
                .map(|family| family.name)
                .collect();

            assert_eq!(
                families(&exported(mode, told.clone())),
                expected,
                "{mode:?}"
            );

            // What both give, they give alike.

            for sample in exported(mode, told) {
                assert!(daemon.contains(&sample), "{sample:?} is not the daemon's");
            }
        }
    }

    #[test]
    fn a_detour_is_named_by_its_id_through_every_reload() {
        // A run's releases are numbered; a detour keeps the ID the daemon
        // gave it whichever release of the run serves.

        assert_eq!(super::release_name(None, 2), "r2");
        assert_eq!(super::release_name(Some("dev-a4de"), 1), "dev-a4de");
        assert_eq!(super::release_name(Some("dev-a4de"), 3), "dev-a4de");

        // A target names the serving release by its number or by the
        // detour's ID, and nothing else.

        assert!(super::names_serving("", "r3", Some("dev-a4de")));
        assert!(super::names_serving("r3", "r3", Some("dev-a4de")));
        assert!(super::names_serving("dev-a4de", "r3", Some("dev-a4de")));
        assert!(!super::names_serving("r2", "r3", Some("dev-a4de")));
        assert!(!super::names_serving("dev-a4de", "r3", None));
    }

    #[test]
    fn the_ring_keeps_the_last_events_numbered_from_one() {
        let events = RunEvents::default();

        for index in 0..RunEvents::KEPT + 4 {
            events.record(
                "worker.started",
                "shop@r1",
                "debug",
                &format!("event {index}"),
            );
        }

        let kept = events.after(0, 1000, &EventFilter::default());
        assert_eq!(kept.len(), RunEvents::KEPT);
        assert_eq!(kept[0].sequence, 5);
        assert_eq!(kept[0].level, "info");
        assert_eq!(kept.last().map(|event| event.sequence), Some(260));

        let later = events.after(258, 1000, &EventFilter::default());
        assert_eq!(
            later.iter().map(|event| event.sequence).collect::<Vec<_>>(),
            [259, 260]
        );
        assert_eq!(events.after(0, 3, &EventFilter::default()).len(), 3);
    }

    #[test]
    fn events_recorded_from_many_threads_are_sent_in_sequence_order() {
        // Issue 1126: a watcher drops an event numbered at or below the
        // last it sent, so events must be sent in their order. Each round
        // stays within the channel's capacity, so the receiver never lags.

        const THREADS: usize = 16;
        const EACH: usize = 15;
        let expected: Vec<u64> = (1..=(THREADS * EACH) as u64).collect();

        for _ in 0..50 {
            let events = std::sync::Arc::new(RunEvents::default());
            let mut receiver = events.subscribe();
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(THREADS));

            let recorders: Vec<_> = (0..THREADS)
                .map(|_| {
                    let events = std::sync::Arc::clone(&events);
                    let barrier = std::sync::Arc::clone(&barrier);

                    std::thread::spawn(move || {
                        barrier.wait();

                        for _ in 0..EACH {
                            events.record("worker.started", "shop@r1", "info", "started");
                        }
                    })
                })
                .collect();

            for recorder in recorders {
                recorder.join().unwrap();
            }

            let mut received = Vec::new();

            while let Ok(event) = receiver.try_recv() {
                received.push(event.sequence);
            }

            assert_eq!(received, expected);
        }
    }

    #[test]
    fn the_newest_events_kept_are_listed_oldest_first() {
        let events = RunEvents::default();

        for index in 0..250 {
            events.record("worker.started", "shop@r1", "info", &format!("{index}"));
        }

        let sequences = |kept: Vec<super::pb::Event>| -> Vec<u64> {
            kept.iter().map(|event| event.sequence).collect()
        };
        assert_eq!(
            sequences(events.latest(0, 200, &EventFilter::default())),
            (51..=250).collect::<Vec<u64>>()
        );
        assert_eq!(
            sequences(events.latest(245, 200, &EventFilter::default())),
            (246..=250).collect::<Vec<u64>>()
        );
        assert!(events.latest(250, 200, &EventFilter::default()).is_empty());
    }

    #[test]
    fn a_filter_picks_among_the_events_kept_and_the_count_is_of_what_matches() {
        let events = RunEvents::default();

        for index in 0..20 {
            let kind = if index % 5 == 0 {
                "worker.exited"
            } else {
                "worker.started"
            };
            events.record(kind, "shop@r1", "info", "");
        }

        let filter = EventFilter::from_request(Some(super::pb::EventFilter {
            types: vec!["*.exited".to_owned()],
            ..Default::default()
        }))
        .unwrap();
        let sequences = |kept: Vec<super::pb::Event>| -> Vec<u64> {
            kept.iter().map(|event| event.sequence).collect()
        };
        assert_eq!(sequences(events.latest(0, 2, &filter)), [11, 16]);
        assert_eq!(sequences(events.after(0, 2, &filter)), [1, 6]);
    }

    #[test]
    fn an_event_a_host_held_keeps_the_time_it_happened() {
        let events = RunEvents::default();
        events.record_at(
            "worker.recycled",
            "shop@r1",
            "info",
            "held",
            None,
            Some(1_700_000_000_000),
        );
        events.record_at(
            "worker.recycled",
            "shop@r1",
            "info",
            "ahead",
            None,
            Some(u64::MAX / 2),
        );
        events.record("worker.recycled", "shop@r1", "info", "now");

        let kept = events.after(0, 10, &EventFilter::default());
        assert_eq!(kept[0].time_unix_ms, 1_700_000_000_000);
        assert!(kept[1].time_unix_ms <= kept[2].time_unix_ms);
        assert_eq!(
            kept.iter().map(|event| event.sequence).collect::<Vec<_>>(),
            [1, 2, 3]
        );
    }
}
