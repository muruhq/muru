//! The access log (design specification sections 11.2 and 13.1).
//!
//! Every request produces a record with its identifier, method, path,
//! status and reason, bytes sent, the worker that served it and timings:
//! queue (waiting for a worker connection), application (until the
//! response head arrived) and total, and the application, release, host,
//! group and mount that served it. Records are kept in a bounded ring in
//! memory for the dashboard and the CLI, and written to the terminal as
//! compact lines or to a file as JSON lines. A filter says which are
//! written: all of them, only errors and slow requests, or none, less the
//! paths it leaves out. The node has one, an application may have its
//! own, and both change while the edge runs, from the daemon's snapshots.
//! An override changes what is written for a period, for one application
//! or every one and some paths or all, and lapses on its own.
//!
//! Lines are written by a thread of their own, fed through a bounded
//! queue, so a slow disk or a reader of standard error that has stopped
//! never holds up a request: the request's task only queues its line, and
//! when the queue is full the line is dropped and counted (section 11.2).
//!
//! A WebSocket's request ends when the worker accepts it: its line is
//! written then, with the handshake's time. The open socket is then kept
//! in a list of its own, counted in its own metrics, and written as a
//! second line, with the same request id, when it closes.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::metrics::{Metrics, SocketKey};

/// How many records the in-memory ring keeps.
/// Records kept in memory for `recent()`, the dashboard and the CLI.
pub const RING_CAPACITY: usize = 1000;

/// How many lines a follower may fall behind before it skips some.
const FOLLOW_CAPACITY: usize = 1024;

/// How many lines may wait for the writer before more are dropped.
const WRITE_QUEUE: usize = 16 * 1024;

/// How much the writer gathers into one write.
const WRITE_BATCH: usize = 64 * 1024;

/// Where access log lines go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Destination {
    /// Compact lines on standard error.
    Terminal,
    /// JSON lines appended to a file.
    File(PathBuf),
    /// Nowhere, whatever the filter says; records are still counted and
    /// kept in memory.
    Off,
}

/// How a record is written to a file (section 11.2).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Format {
    /// One JSON object a line, which Muru's own tools read.
    #[default]
    Json,
    /// The combined log format of Apache and nginx, for log analyzers.
    Combined,
}

impl Format {
    /// The format a word names; none for a word that names none.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "json" => Some(Self::Json),
            "combined" => Some(Self::Combined),
            _ => None,
        }
    }

    /// The word for the format.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Combined => "combined",
        }
    }
}

/// What a record keeps of its target's query string, and of its
/// redirects' (section 11.2).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Query {
    /// The target as it came.
    #[default]
    Keep,
    /// The values of secret parameters masked, by the rule the
    /// development request record uses (section 11.7).
    Mask,
    /// The path alone.
    Drop,
}

impl Query {
    /// The choice a word names: `keep`, `mask` or `drop`; none for a
    /// word that names none.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "keep" => Some(Self::Keep),
            "mask" => Some(Self::Mask),
            "drop" => Some(Self::Drop),
            _ => None,
        }
    }

    /// The word for the choice.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Keep => "keep",
            Self::Mask => "mask",
            Self::Drop => "drop",
        }
    }

    /// A target as this choice writes it.
    pub fn apply(self, target: &str) -> String {
        match self {
            Self::Keep => target.to_owned(),
            Self::Mask => crate::recorder::mask_query(target),
            Self::Drop => target.split('?').next().unwrap_or("").to_owned(),
        }
    }
}

/// Which records are written.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Mode {
    /// Every record.
    #[default]
    On,
    /// 4xx and 5xx responses, requests at least as slow as the threshold,
    /// and WebSockets that closed other than normally or going away.
    Errors,
    /// None; records are still counted and kept in memory.
    Off,
}

impl Mode {
    /// The mode a configuration names: `on`, `errors` or `off`.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "on" => Some(Self::On),
            "errors" => Some(Self::Errors),
            "off" => Some(Self::Off),
            _ => None,
        }
    }

    /// The mode's name, as the configuration writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Errors => "errors",
            Self::Off => "off",
        }
    }
}

/// Which records are written: the mode, the threshold `errors` counts a
/// request as slow from, and the paths never written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filter {
    /// Which records are written.
    pub mode: Mode,
    /// Requests at least this slow are written under `Mode::Errors`.
    pub slow: Duration,
    /// Path patterns whose requests are not written (`*` matches anything,
    /// `?` one character); they are still kept in memory.
    pub exclude: Vec<String>,
    /// How records are written to a file.
    pub format: Format,
    /// What records keep of the query string.
    pub query: Query,
}

impl Default for Filter {
    fn default() -> Self {
        Self {
            mode: Mode::On,
            slow: Duration::from_secs(1),
            exclude: Vec::new(),
            format: Format::Json,
            query: Query::Keep,
        }
    }
}

impl Filter {
    /// The filter a snapshot carries.
    pub fn from_message(message: &muru_proto::edge::v1::AccessLog) -> Self {
        Self {
            mode: Mode::parse(&message.mode).unwrap_or_default(),
            slow: Duration::from_millis(message.slow_ms),
            exclude: message.exclude.clone(),
            format: Format::parse(&message.format).unwrap_or_default(),
            query: Query::parse(&message.query).unwrap_or_default(),
        }
    }

    /// The filter as a snapshot carries it.
    pub fn to_message(&self) -> muru_proto::edge::v1::AccessLog {
        muru_proto::edge::v1::AccessLog {
            mode: self.mode.as_str().to_owned(),
            slow_ms: u64::try_from(self.slow.as_millis()).unwrap_or(u64::MAX),
            exclude: self.exclude.clone(),
            format: self.format.as_str().to_owned(),
            query: self.query.as_str().to_owned(),
        }
    }
}

/// A virtual host's or an application's own choice of which records are
/// written, laid over the node's filter: a key it leaves out is the
/// level beneath's, and its paths are left out besides theirs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Choice {
    /// Which records are written, when the level says.
    pub mode: Option<Mode>,
    /// Requests at least this slow are written under `Mode::Errors`,
    /// when the level says.
    pub slow: Option<Duration>,
    /// Path patterns whose requests are not written, besides those of
    /// the levels beneath.
    pub exclude: Vec<String>,
    /// How a virtual host's records are written, when the host says.
    pub format: Option<Format>,
    /// The file that takes a virtual host's records in place of the
    /// node's, when the host names one.
    pub file: Option<Arc<Path>>,
    /// What a virtual host's records keep of the query string, when the
    /// host says.
    pub query: Option<Query>,
}

impl Choice {
    /// The choice a snapshot carries.
    pub fn from_message(message: &muru_proto::edge::v1::AccessLogChoice) -> Self {
        Self {
            mode: Mode::parse(&message.mode),
            slow: message.slow_ms.map(Duration::from_millis),
            exclude: message.exclude.clone(),
            format: Format::parse(&message.format),
            file: (!message.file.is_empty()).then(|| Arc::from(Path::new(&message.file))),
            query: Query::parse(&message.query),
        }
    }

    /// The choice as a snapshot carries it.
    pub fn to_message(&self) -> muru_proto::edge::v1::AccessLogChoice {
        muru_proto::edge::v1::AccessLogChoice {
            mode: self.mode.map_or("", Mode::as_str).to_owned(),
            slow_ms: self
                .slow
                .map(|slow| u64::try_from(slow.as_millis()).unwrap_or(u64::MAX)),
            exclude: self.exclude.clone(),
            format: self.format.map_or("", Format::as_str).to_owned(),
            file: self
                .file
                .as_ref()
                .map(|file| file.display().to_string())
                .unwrap_or_default(),
            query: self.query.map_or("", Query::as_str).to_owned(),
        }
    }

    /// Whether the level says nothing.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Whether a record is written under a mode, a slow threshold and the
/// paths each level leaves out.
fn writes(mode: Mode, slow: Duration, exclude: &[&[String]], record: &Record) -> bool {
    // A WebSocket's close is shown with the errors when it ended other
    // than in order; its lifetime is not a slow request.

    match (mode, &record.websocket) {
        (Mode::Off, _) => return false,
        (Mode::Errors, Some(end)) if matches!(end.close, "normal" | "going_away") => {
            return false;
        }
        (Mode::Errors, None) if record.status < 400 && record.total < slow => {
            return false;
        }
        _ => {}
    }

    let path = record.path();
    !exclude
        .iter()
        .flat_map(|level| level.iter())
        .any(|pattern| glob_matches(pattern, path))
}

/// A change to which records are written, for a period, over the
/// filters: for one application or every one, and for some paths or
/// every path. A record it covers is written by its mode, with the slow
/// threshold of the filter it replaces; one that names paths writes them
/// even where the filter leaves them out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Override {
    /// Which of the records it covers are written.
    pub mode: Mode,
    /// The application it covers, or every one when empty.
    pub app: String,
    /// The path patterns it covers, or every path when empty.
    pub paths: Vec<String>,
    /// When it ends.
    pub until: SystemTime,
}

impl Override {
    /// The override a request for one asks for, from now for `duration`:
    /// the mode is on, errors or off, and the period more than nothing.
    pub fn requested(
        mode: &str,
        app: &str,
        paths: &[String],
        duration: Duration,
    ) -> Result<Self, String> {
        let mode = Mode::parse(mode).ok_or_else(|| format!("{mode:?} is not on, errors or off"))?;

        if duration.is_zero() {
            return Err("a change to the access log lasts for a period: give --for".to_owned());
        }

        Ok(Self {
            mode,
            app: app.to_owned(),
            paths: paths.to_vec(),
            until: SystemTime::now() + duration,
        })
    }

    /// What it writes, as a phrase: "only errors and slow requests of
    /// shop to /api/*".
    pub fn describe(&self) -> String {
        let mut text = match self.mode {
            Mode::On => "every request",
            Mode::Errors => "only errors and slow requests",
            Mode::Off => "no request",
        }
        .to_owned();

        if !self.app.is_empty() {
            text.push_str(&format!(" of {}", self.app));
        }

        if !self.paths.is_empty() {
            text.push_str(&format!(" to {}", self.paths.join(", ")));
        }

        text
    }

    /// The override as the admin API reported it.
    pub fn from_admin_message(message: &muru_proto::admin::v1::AccessLogOverride) -> Self {
        Self {
            mode: Mode::parse(&message.mode).unwrap_or_default(),
            app: message.app.clone(),
            paths: message.paths.clone(),
            until: UNIX_EPOCH + Duration::from_millis(message.until_unix_ms),
        }
    }

    /// The override as the admin API reports it.
    pub fn to_admin_message(&self) -> muru_proto::admin::v1::AccessLogOverride {
        muru_proto::admin::v1::AccessLogOverride {
            mode: self.mode.as_str().to_owned(),
            app: self.app.clone(),
            paths: self.paths.clone(),
            until_unix_ms: self.until_unix_ms(),
        }
    }

    /// The override a message carries.
    pub fn from_message(message: &muru_proto::edge::v1::AccessLogOverride) -> Self {
        Self {
            mode: Mode::parse(&message.mode).unwrap_or_default(),
            app: message.app.clone(),
            paths: message.paths.clone(),
            until: UNIX_EPOCH + Duration::from_millis(message.until_unix_ms),
        }
    }

    /// The override as a snapshot carries it.
    pub fn to_message(&self) -> muru_proto::edge::v1::AccessLogOverride {
        muru_proto::edge::v1::AccessLogOverride {
            mode: self.mode.as_str().to_owned(),
            app: self.app.clone(),
            paths: self.paths.clone(),
            until_unix_ms: self.until_unix_ms(),
        }
    }

    /// When it ends, in Unix milliseconds.
    pub fn until_unix_ms(&self) -> u64 {
        self.until.duration_since(UNIX_EPOCH).map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
    }

    /// Whether it is still in force at `now`.
    pub fn in_force(&self, now: SystemTime) -> bool {
        now < self.until
    }

    /// Whether it covers a record of `app` at `path`.
    pub fn covers(&self, app: &str, path: &str) -> bool {
        (self.app.is_empty() || self.app == app)
            && (self.paths.is_empty()
                || self.paths.iter().any(|pattern| glob_matches(pattern, path)))
    }
}

/// The filters in force: the node's, and the choices of the virtual
/// hosts and the applications that have their own, an application's
/// over its host's over the node's.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filters {
    /// The filter for every request no host or application chooses for.
    pub node: Filter,
    /// Virtual hosts' own choices, by configured name.
    pub hosts: BTreeMap<String, Choice>,
    /// Applications' own choices, by name.
    pub apps: BTreeMap<String, Choice>,
    /// Changes for a period, the newest last; those past their end are
    /// ignored.
    pub overrides: Vec<Override>,
}

impl Filters {
    /// The filters with one for the node and no host's or application's
    /// own.
    pub fn node(filter: Filter) -> Self {
        Self {
            node: filter,
            hosts: BTreeMap::new(),
            apps: BTreeMap::new(),
            overrides: Vec::new(),
        }
    }

    /// The filters a snapshot carries, or none when it carries no
    /// choice, which leaves the current ones in force.
    pub fn from_snapshot(snapshot: &muru_proto::edge::v1::Snapshot) -> Option<Self> {
        let node = snapshot.access_log.as_ref()?;
        let hosts = snapshot
            .hosts
            .iter()
            .filter_map(|entry| {
                let choice = entry.access_log.as_ref()?;
                Some((entry.name.clone(), Choice::from_message(choice)))
            })
            .collect();
        let apps = snapshot
            .apps
            .iter()
            .filter_map(|entry| {
                let choice = entry.access_log.as_ref()?;
                Some((entry.app.clone(), Choice::from_message(choice)))
            })
            .collect();

        Some(Self {
            node: Filter::from_message(node),
            hosts,
            apps,
            overrides: snapshot
                .access_log_overrides
                .iter()
                .map(Override::from_message)
                .collect(),
        })
    }

    /// Whether any record is written in the combined format, which
    /// names the request's referrer and user agent.
    fn wants_agent(&self) -> bool {
        self.node.format == Format::Combined
            || self
                .hosts
                .values()
                .any(|choice| choice.format == Some(Format::Combined))
    }

    /// What a record keeps of the query string: its virtual host's
    /// choice, else the node's.
    fn query(&self, record: &Record) -> Query {
        self.hosts
            .get(&record.virtual_host)
            .and_then(|choice| choice.query)
            .unwrap_or(self.node.query)
    }

    /// How a record is written to a file, and to which: its virtual
    /// host's format and file, else the node's.
    fn target(&self, record: &Record) -> (Format, Option<Arc<Path>>) {
        let host = self.hosts.get(&record.virtual_host);
        (
            host.and_then(|choice| choice.format)
                .unwrap_or(self.node.format),
            host.and_then(|choice| choice.file.clone()),
        )
    }

    /// Whether a record is written: by the newest override in force that
    /// covers it, else by the filter of its application over its host's
    /// over the node's.
    fn shows(&self, record: &Record) -> bool {
        let host = self.hosts.get(&record.virtual_host);
        let app = self.apps.get(&record.app);
        let levels = [app, host];
        let mode = levels
            .iter()
            .find_map(|level| level.and_then(|choice| choice.mode))
            .unwrap_or(self.node.mode);
        let slow = levels
            .iter()
            .find_map(|level| level.and_then(|choice| choice.slow))
            .unwrap_or(self.node.slow);
        let exclude = [
            &self.node.exclude[..],
            host.map_or(&[][..], |choice| &choice.exclude),
            app.map_or(&[][..], |choice| &choice.exclude),
        ];

        if !self.overrides.is_empty() {
            let now = SystemTime::now();
            let path = record.path();
            let covering = self
                .overrides
                .iter()
                .rev()
                .find(|change| change.in_force(now) && change.covers(&record.app, path));

            if let Some(change) = covering {
                let exclude = if change.paths.is_empty() {
                    &exclude[..]
                } else {
                    &[]
                };

                return writes(change.mode, slow, exclude, record);
            }
        }

        writes(mode, slow, &exclude, record)
    }
}

/// Access log settings.
#[derive(Debug, Clone)]
pub struct Config {
    /// Where lines go.
    pub destination: Destination,
    /// Which records are written until a snapshot says otherwise.
    pub filter: Filter,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            destination: Destination::Terminal,
            filter: Filter::default(),
        }
    }
}

/// Where a request's time went, phase by phase (section 11.1): the
/// stretches the edge timed itself, and those the worker reported on its
/// response head (section 5.3). A phase is none where it does not apply,
/// as the event loop's for WSGI, where the request did not reach it, as
/// the worker's for a response the edge made itself, or where the two
/// processes' clocks could not be compared.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Phases {
    /// Routing and selection at the edge, from the request's arrival to
    /// the start of its wait for a worker slot.
    pub edge: Option<Duration>,
    /// Opening a connection to the worker, HELLO included, for a
    /// request that found none idle in the pool. It is part of the
    /// request's queue time as well.
    pub connect: Option<Duration>,
    /// The request head crossing to the worker.
    pub transit: Option<Duration>,
    /// Waiting for a thread of the worker to start the request.
    pub pickup: Option<Duration>,
    /// That thread waiting for the GIL.
    pub gil: Option<Duration>,
    /// Building the environ or scope.
    pub prepare: Option<Duration>,
    /// ASGI: waiting for the event loop to run the request's task.
    pub event_loop: Option<Duration>,
    /// The application, until it produced the response head.
    pub handler: Option<Duration>,
    /// The response head crossing back to the edge.
    pub returning: Option<Duration>,
    /// From the response head reaching the edge to the request's end.
    pub body: Option<Duration>,
}

impl Phases {
    /// The names the phases are exported and logged under, in the order
    /// a request goes through them.
    pub const NAMES: [&'static str; 10] = [
        "edge", "connect", "transit", "pickup", "gil", "prepare", "loop", "handler", "return",
        "body",
    ];

    /// Each phase with its name, in the order of `NAMES`.
    pub fn named(&self) -> [(&'static str, Option<Duration>); 10] {
        [
            ("edge", self.edge),
            ("connect", self.connect),
            ("transit", self.transit),
            ("pickup", self.pickup),
            ("gil", self.gil),
            ("prepare", self.prepare),
            ("loop", self.event_loop),
            ("handler", self.handler),
            ("return", self.returning),
            ("body", self.body),
        ]
    }

    /// Take the worker's stretches from its response head, and the
    /// head's crossing from the worker's reading of the monotonic clock
    /// as it produced the head and the edge's, `received_mono_ns`, as it
    /// decoded it.
    pub fn take_worker(
        &mut self,
        head: &muru_proto::worker::v1::ResponseHead,
        received_mono_ns: u64,
    ) {
        let micros = |stretch: Option<u64>| stretch.map(Duration::from_micros);

        self.transit = micros(head.transit_us);
        self.pickup = micros(head.pickup_us);
        self.gil = micros(head.gil_us);
        self.prepare = micros(head.prepare_us);
        self.event_loop = micros(head.loop_us);
        self.handler = micros(head.handler_us);
        self.returning = muru_proto::clock::crossing(head.head_sent_mono_ns, received_mono_ns);
    }

    /// The worker's stretches, from the request head leaving the edge to
    /// the response head reaching it, summed: what the `application`
    /// time of the request is made of. None when the worker reported
    /// none.
    pub fn in_worker(&self) -> Option<Duration> {
        let stretches = [
            self.transit,
            self.pickup,
            self.gil,
            self.prepare,
            self.event_loop,
            self.handler,
            self.returning,
        ];

        stretches
            .iter()
            .any(Option::is_some)
            .then(|| stretches.iter().flatten().sum())
    }

    /// The request's delay: how long it waited inside its worker before
    /// the application was called, for a thread to pick it up, for the
    /// GIL, and under ASGI for the event loop to run it. It is inside
    /// the request's application time, and its wait for a worker is not
    /// in it.
    pub fn delayed(&self) -> Duration {
        [self.pickup, self.gil, self.event_loop]
            .iter()
            .flatten()
            .sum()
    }
}

/// The least a request's delay inside its worker for the compact line
/// to say so.
pub const DELAY_SHOWN: Duration = Duration::from_micros(100);

/// What a request waited for at the points its worker measures a wait
/// (section 5.3), said with the response's end. Each is
/// none where it does not apply, as a GIL wait on a build without one,
/// and all are none when the worker said nothing: a response the edge
/// made, one cut short, or a worker from before the totals.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Waits {
    /// The request's waits for the GIL where the worker hands it to
    /// Python, summed: as a thread picks it up (its `gil` phase), and
    /// for ASGI at each wake of its task. A wait in the middle of the
    /// application's own Python is not in it.
    pub gil_wait: Option<Duration>,
    /// How many times it waited.
    pub gil_waits: Option<u32>,
    /// The time of the garbage collections that ran while it was in
    /// flight.
    pub gc_pause: Option<Duration>,
    /// ASGI: the time it waited for the event loop to run its task, at
    /// its start (its `loop` phase) and at each wake since.
    pub loop_held: Option<Duration>,
}

impl Waits {
    /// Take the totals a worker sent, on an END frame or a TOTALS frame.
    pub fn take(&mut self, end: &muru_proto::worker::v1::End) {
        let micros = |total: Option<u64>| total.map(Duration::from_micros);

        self.gil_wait = micros(end.gil_wait_us).or(self.gil_wait);
        self.gil_waits = end.gil_waits.or(self.gil_waits);
        self.gc_pause = micros(end.gc_pause_us).or(self.gc_pause);
        self.loop_held = micros(end.loop_held_us).or(self.loop_held);
    }
}

/// The stretches of a request that are its client's (section 11.1):
/// how long the request took to arrive, and how long the client kept
/// the edge from sending the response. Each is none where it was not
/// measured.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClientTimes {
    /// From the request's first byte on its connection to its head
    /// being parsed, with the time receiving a body the edge reads
    /// before it sends the request on, an upload's. The first part is
    /// known on HTTP/1.x, for a request read after the response before
    /// it.
    pub read: Option<Duration>,
    /// The time, over the response, from the edge handing a piece of
    /// its body on to the next piece being asked for. None for a
    /// response sent in one piece, and for one that did not come from
    /// a worker.
    pub send_blocked: Option<Duration>,
}

/// One request, as logged.
#[derive(Debug, Clone)]
pub struct Record {
    /// When the request arrived.
    pub started: SystemTime,
    /// The request identifier (section 4.19).
    pub request_id: String,
    /// The client address.
    pub client: IpAddr,
    /// The application served, or empty when nothing names it.
    pub app: String,
    /// The release served, or empty when nothing names it.
    pub release: String,
    /// The virtual host that matched, else the host the client asked for.
    pub host: String,
    /// The configured name of the virtual host that took the request,
    /// which chooses its filter, format and file; empty without one.
    pub virtual_host: String,
    /// The request's Referer header, kept only while some record is
    /// written in the combined format.
    pub referer: Option<String>,
    /// The request's User-Agent header, kept likewise.
    pub user_agent: Option<String>,
    /// The worker group: `default`, or a named group's name.
    pub group: String,
    /// The mount: `default`, or a named mount's name.
    pub mount: String,
    /// The routing snapshot's version, 0 for a development run.
    pub snapshot: u64,
    /// The HTTP method.
    pub method: String,
    /// The path with its query string.
    pub target: String,
    /// The path the release sees, which its own rules are matched
    /// against, when it is not the client's: a route strips part of it,
    /// a rewrite rule gives another, or the request was sent on.
    pub app_path: Option<String>,
    /// The HTTP version, for example HTTP/1.1.
    pub version: String,
    /// The name of the listener the request arrived on: its address,
    /// `unix:` and the socket's path, or `tunnel`.
    pub listener: String,
    /// The response status.
    pub status: u16,
    /// The Appendix C.3 reason when the edge generated the response.
    pub reason: String,
    /// Body bytes sent to the client.
    pub bytes: u64,
    /// Body bytes received from the client.
    pub received: u64,
    /// The index of the worker that served the request, if one did.
    pub worker: Option<usize>,
    /// The application thread of that worker that ran the request, by
    /// its index among the worker's (issue 1408); none for a request no
    /// worker served or one that ran on an event loop alone.
    pub thread: Option<u32>,
    /// Section 4.8: the request was sent again to another worker after
    /// the first closed its connection before reading it.
    pub retried: bool,
    /// Time spent waiting for a worker connection.
    pub queue: Duration,
    /// Time from dispatch until the response head arrived.
    pub application: Duration,
    /// Time from arrival until the response was complete.
    pub total: Duration,
    /// Where the time went, phase by phase.
    pub phases: Phases,
    /// What the request waited for where its worker measures a wait.
    pub waits: Waits,
    /// The stretches that were its client's.
    pub client_times: ClientTimes,
    /// The targets the request was redirected to internally (section
    /// 4.10), in order; empty when it was served where it arrived.
    pub redirects: Vec<String>,
    /// The rewrite rules the request went through (section 4.23), a
    /// route's and then the release's, each as `LEVEL FROM -> PATH`;
    /// empty when none matched.
    pub rewrites: Vec<String>,
    /// The client's class (section 4.14).
    pub client_class: String,
    /// How a WebSocket ended, on the record written when it closes, whose
    /// time is the close, whose total is how long it was open and whose
    /// bytes are those sent to the client; none on any other record.
    pub websocket: Option<WebSocketEnd>,
    /// The interface the worker handed the request to, `asgi` or `wsgi`
    /// (section 6.14); none for a request served where it arrived.
    pub handoff: Option<&'static str>,
    /// The connection the request arrived on, by an ID from the request
    /// ID generator given when it was accepted (section 11.7).
    pub connection: String,
    /// The request's position on its connection, 1 for the first.
    pub connection_requests: u64,
}

/// How a WebSocket ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebSocketEnd {
    /// Which side closed first: `client`, `application` or `edge`.
    pub by: &'static str,
    /// The close code.
    pub code: u16,
    /// The outcome, from a fixed set: normal, going_away, idle_timeout,
    /// drained, abnormal, too_large, protocol_error, server_error or other.
    pub close: &'static str,
    /// Messages received from the client.
    pub received: u64,
    /// Messages sent to the client.
    pub sent: u64,
    /// Bytes received from the client.
    pub received_bytes: u64,
}

/// The outcome of a WebSocket's close, for the metrics and the log, from
/// the side that closed first and its code.
pub fn close_outcome(by: &str, code: u16) -> &'static str {
    match (by, code) {
        (_, 1000 | 1005) => "normal",
        ("edge", 1001) => "idle_timeout",
        (_, 1001) => "going_away",
        (_, 1006) => "abnormal",
        (_, 1009) => "too_large",
        (_, 1002 | 1007) => "protocol_error",
        (_, 1011) => "server_error",
        _ => "other",
    }
}

/// A WebSocket open now, as the edge lists it.
#[derive(Debug, Clone)]
pub struct OpenWebSocket {
    /// The request id of its handshake.
    pub request_id: String,
    /// The client address.
    pub client: IpAddr,
    /// The application.
    pub app: String,
    /// The release.
    pub release: String,
    /// The virtual host.
    pub host: String,
    /// The worker group.
    pub group: String,
    /// The mount.
    pub mount: String,
    /// The path, without the query string.
    pub path: String,
    /// The worker it is held on.
    pub worker: Option<usize>,
    /// When the worker accepted it.
    pub opened: SystemTime,
    /// How long it has been open.
    pub age: Duration,
    /// Messages received from the client.
    pub received: u64,
    /// Messages sent to the client.
    pub sent: u64,
    /// Bytes received from the client.
    pub received_bytes: u64,
    /// Bytes sent to the client.
    pub sent_bytes: u64,
}

/// One open WebSocket's record and running counts.
#[derive(Debug)]
struct Socket {
    record: Record,
    opened: Instant,
    opened_at: SystemTime,
    received: AtomicU64,
    sent: AtomicU64,
    received_bytes: AtomicU64,
    sent_bytes: AtomicU64,
}

impl Socket {
    fn listed(&self) -> OpenWebSocket {
        OpenWebSocket {
            request_id: self.record.request_id.clone(),
            client: self.record.client,
            app: self.record.app.clone(),
            release: self.record.release.clone(),
            host: self.record.host.clone(),
            group: self.record.group.clone(),
            mount: self.record.mount.clone(),
            path: self.record.path().to_owned(),
            worker: self.record.worker,
            opened: self.opened_at,
            age: self.opened.elapsed(),
            received: self.received.load(Ordering::Relaxed),
            sent: self.sent.load(Ordering::Relaxed),
            received_bytes: self.received_bytes.load(Ordering::Relaxed),
            sent_bytes: self.sent_bytes.load(Ordering::Relaxed),
        }
    }

    fn key(&self) -> SocketKey {
        SocketKey {
            app: self.record.app.clone(),
            release: self.record.release.clone(),
            group: self.record.group.clone(),
            mount: self.record.mount.clone(),
        }
    }
}

/// An open WebSocket, listed and counted until it is closed or dropped;
/// dropped without `close`, it is recorded as closed abnormally by the
/// edge.
pub struct WebSocket {
    log: Arc<AccessLog>,
    id: u64,
    socket: Arc<Socket>,
    end: Option<(&'static str, u16, &'static str)>,
}

impl WebSocket {
    /// A message of `bytes` arrived from the client.
    pub fn received(&self, bytes: u64) {
        self.socket.received.fetch_add(1, Ordering::Relaxed);
        self.socket
            .received_bytes
            .fetch_add(bytes, Ordering::Relaxed);
    }

    /// A message of `bytes` went to the client.
    pub fn sent(&self, bytes: u64) {
        self.socket.sent.fetch_add(1, Ordering::Relaxed);
        self.socket.sent_bytes.fetch_add(bytes, Ordering::Relaxed);
    }

    /// The socket has closed, `by` the side that closed first with `code`.
    pub fn close(self, by: &'static str, code: u16) {
        self.close_as(by, code, close_outcome(by, code));
    }

    /// The socket has closed with an outcome its code does not tell, such
    /// as `drained` for one its worker closed on its way to stopping.
    pub fn close_as(mut self, by: &'static str, code: u16, close: &'static str) {
        self.end = Some((by, code, close));
    }
}

impl Drop for WebSocket {
    fn drop(&mut self) {
        let (by, code, close) = self.end.unwrap_or(("edge", 1006, "abnormal"));
        let socket = &self.socket;
        let lifetime = socket.opened.elapsed();
        self.log
            .websockets
            .lock()
            .expect("websockets poisoned")
            .remove(&self.id);
        self.log
            .metrics
            .close_websocket(&socket.key(), by, close, lifetime);

        let mut record = socket.record.clone();
        record.started = SystemTime::now();
        record.total = lifetime;
        record.bytes = socket.sent_bytes.load(Ordering::Relaxed);
        record.received = socket.received_bytes.load(Ordering::Relaxed);
        self.log
            .metrics
            .count_websocket_bytes(&record, record.received, record.bytes);
        record.websocket = Some(WebSocketEnd {
            by,
            code,
            close,
            received: socket.received.load(Ordering::Relaxed),
            sent: socket.sent.load(Ordering::Relaxed),
            received_bytes: socket.received_bytes.load(Ordering::Relaxed),
        });
        self.log.keep(record);
    }
}

impl Record {
    fn path(&self) -> &str {
        self.target.split('?').next().unwrap_or("")
    }

    /// What a request filter reads of the record.
    pub fn facts(&self) -> muru_common::filters::Facts<'_> {
        let client_path = self.path();

        // The total of a WebSocket closing is how long it was open.

        let total = self.websocket.is_none().then_some(self.total);

        muru_common::filters::Facts {
            client_path,
            app_path: self.app_path.as_deref().unwrap_or(client_path),
            method: &self.method,
            hosts: [
                Some(self.host.as_str()),
                Some(self.virtual_host.as_str()).filter(|name| !name.is_empty()),
                None,
            ],
            virtual_host: &self.virtual_host,
            client_class: &self.client_class,
            app: &self.app,
            group: &self.group,
            status: Some(self.status),
            reason: Some(&self.reason),
            total,
            websocket_close: self.websocket.as_ref().map(|end| end.close),
        }
    }

    /// What the request waited in all (section 11.1): for a worker, for
    /// a thread of it, for the GIL and for the event loop. The last two
    /// are the worker's totals for the request where it sent
    /// them, which take in the phases of the same names, and the phases
    /// otherwise.
    pub fn waited(&self) -> Duration {
        let gil = self.waits.gil_wait.or(self.phases.gil);
        let event_loop = self.waits.loop_held.or(self.phases.event_loop);

        self.queue
            + [self.phases.pickup, gil, event_loop]
                .iter()
                .flatten()
                .sum::<Duration>()
    }
}

/// Requests and 5xx responses completed within one second.
#[derive(Debug, Default, Clone, Copy)]
struct Bucket {
    second: u64,
    requests: u64,
    errors: u64,
}

/// Seconds of per-second counters kept.
const MINUTE: usize = 60;

/// Totals for the last minute, from the per-second counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Minute {
    /// Requests completed.
    pub requests: u64,
    /// Responses with a 5xx status.
    pub errors: u64,
    /// Seconds the totals cover: fewer than 60 while the log is younger
    /// than a minute, never fewer than 1.
    pub seconds: u64,
}

/// The access log: a ring of recent records, per-second counters for the
/// last minute, the request metrics, and the configured output.
pub struct AccessLog {
    destination: Destination,
    /// Which records are written, swapped whole by `set_filters`.
    filters: RwLock<Filters>,
    /// Whether the filters write any record in the combined format, kept
    /// beside them so a request asks without taking their lock.
    agent: AtomicBool,
    ring: Mutex<VecDeque<Record>>,
    minute: Mutex<[Bucket; MINUTE]>,
    metrics: Metrics,
    started: u64,
    /// The writer thread's queue, unless lines go nowhere.
    writer: Option<std::sync::mpsc::SyncSender<Message>>,
    /// The WebSockets open now, by a number of their own.
    websockets: Mutex<BTreeMap<u64, Arc<Socket>>>,
    next_websocket: AtomicU64,
    /// The requests in flight now (section 11.7), by a number of their
    /// own, spread over maps by that number so that a request's arrival
    /// and end never queue on one lock behind every other request's.
    live: Vec<Mutex<HashMap<u64, Arc<Live>>>>,
    next_live: AtomicU64,
    /// Each record as its JSON line, for a follower such as `muructl
    /// logs --access` under a development run (section 13.1).
    lines: tokio::sync::broadcast::Sender<String>,
    /// Each record as it is kept, for the watchers of finished requests
    /// (section 11.12). A watcher that is behind by more than the
    /// channel holds is told how many it missed.
    finished: tokio::sync::broadcast::Sender<Arc<Record>>,
}

/// How many finished requests a watcher of them may be behind.
pub(crate) const FINISHED_CAPACITY: usize = 8192;

/// How many maps the requests in flight are spread over.
const LIVE_SHARDS: usize = 16;

/// A request in flight, from its arrival to the end of its response:
/// counted in the metrics and listed (section 11.7) until this is
/// dropped. What the edge learns of it meanwhile, which worker took it
/// and on which side, whether it streams, is noted here.
pub struct InFlight {
    log: Arc<AccessLog>,
    id: u64,
    live: Arc<Live>,
}

impl InFlight {
    /// A worker took the request: it runs there now, on the worker's
    /// threads or on its event loop.
    pub fn dispatched(&self, worker: usize, on_loop: bool) {
        let mut progress = self.live.progress.lock().expect("live request poisoned");
        progress.running = true;
        progress.worker = Some(worker);
        progress.side = if on_loop { Side::Loop } else { Side::Threads };
        progress.kind = if on_loop { Kind::Asgi } else { Kind::Wsgi };
    }

    /// A gRPC call a worker took.
    pub fn grpc(&self, worker: usize, on_loop: bool) {
        self.dispatched(worker, on_loop);
        self.live
            .progress
            .lock()
            .expect("live request poisoned")
            .kind = Kind::Grpc;
    }

    /// The request went to a managed server (section 9.9).
    pub fn upstream(&self) {
        let mut progress = self.live.progress.lock().expect("live request poisoned");
        progress.running = true;
        progress.kind = Kind::Upstream;
    }

    /// The worker handed the request to its other interface (section
    /// 6.14), so it counts against that side now.
    pub fn handed(&self, to_loop: bool) {
        let mut progress = self.live.progress.lock().expect("live request poisoned");
        progress.side = if to_loop { Side::Loop } else { Side::Threads };
        progress.kind = Kind::Handoff;
    }

    /// The response head asked for immediate flushing: the response
    /// streams, for as long as it needs to (section 7.6).
    pub fn streaming(&self) {
        self.live
            .progress
            .lock()
            .expect("live request poisoned")
            .streaming = true;
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.log.metrics.finish(&self.live.app, &self.live.release);
        self.log.live[shard(self.id)]
            .lock()
            .expect("live requests poisoned")
            .remove(&self.id);
    }
}

/// The map a request in flight is kept in.
fn shard(id: u64) -> usize {
    (id % LIVE_SHARDS as u64) as usize
}

/// A request in flight: what was known when it arrived, and its progress.
struct Live {
    started: Instant,
    started_at: SystemTime,
    request_id: String,
    client: IpAddr,
    app: String,
    release: String,
    group: String,
    method: String,
    target: String,
    progress: Mutex<Progress>,
}

/// What the edge has learned of a request in flight since it arrived.
#[derive(Clone, Copy, Default)]
struct Progress {
    /// A worker or a managed server has it; until then it is queued.
    running: bool,
    worker: Option<usize>,
    side: Side,
    kind: Kind,
    streaming: bool,
}

/// The count a request in flight is charged to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Side {
    /// None yet, or none: a request to a managed server.
    #[default]
    None,
    /// A worker's application threads.
    Threads,
    /// A worker's event loop.
    Loop,
}

/// What kind of request it is, as far as the edge can tell.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Kind {
    #[default]
    Unknown,
    Wsgi,
    Asgi,
    Grpc,
    Handoff,
    Upstream,
}

/// A request in flight, as the edge lists it (section 11.7).
#[derive(Debug, Clone)]
pub struct LiveRequest {
    /// The request identifier.
    pub request_id: String,
    /// The client address.
    pub client: IpAddr,
    /// The application.
    pub app: String,
    /// The release.
    pub release: String,
    /// The worker group.
    pub group: String,
    /// The HTTP method.
    pub method: String,
    /// The path with its query string.
    pub target: String,
    /// When it arrived.
    pub started: SystemTime,
    /// How long ago.
    pub age: Duration,
    /// A worker or a managed server has it; otherwise it is queued.
    pub running: bool,
    /// Its kind as of now: `wsgi`, `wsgi streaming`, `asgi`, `asgi
    /// streaming`, `grpc`, `handoff` or `upstream`; `-` while queued.
    pub kind: String,
    /// The worker that has it.
    pub worker: Option<usize>,
    /// The count it is charged to.
    pub side: Side,
}

impl Live {
    fn listed(&self, now: Instant) -> LiveRequest {
        let progress = *self.progress.lock().expect("live request poisoned");

        let kind = match (progress.kind, progress.streaming) {
            (Kind::Wsgi, false) => "wsgi",
            (Kind::Wsgi, true) => "wsgi streaming",
            (Kind::Asgi, false) => "asgi",
            (Kind::Asgi, true) => "asgi streaming",
            (Kind::Grpc, _) => "grpc",
            (Kind::Handoff, _) => "handoff",
            (Kind::Upstream, _) => "upstream",
            (Kind::Unknown, _) => "-",
        };

        LiveRequest {
            request_id: self.request_id.clone(),
            client: self.client,
            app: self.app.clone(),
            release: self.release.clone(),
            group: self.group.clone(),
            method: self.method.clone(),
            target: self.target.clone(),
            started: self.started_at,
            age: now.saturating_duration_since(self.started),
            running: progress.running,
            kind: kind.to_owned(),
            worker: progress.worker,
            side: progress.side,
        }
    }
}

fn unix_seconds(time: SystemTime) -> u64 {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

impl AccessLog {
    /// Prepare the log, opening the file when lines go to one, and start
    /// the thread that writes them.
    pub fn new(config: Config) -> io::Result<Self> {
        let output = match &config.destination {
            Destination::File(path) => Some(Output::File {
                file: OpenOptions::new().create(true).append(true).open(path)?,
                path: path.clone(),
            }),
            Destination::Terminal => Some(Output::Terminal),
            Destination::Off => None,
        };

        Self::with_output(config, output)
    }

    /// Prepare the log writing to `output`, or nowhere.
    fn with_output(config: Config, output: Option<Output>) -> io::Result<Self> {
        let metrics = Metrics::default();

        let writer = match output {
            Some(output) => {
                let (queue, lines) = std::sync::mpsc::sync_channel(WRITE_QUEUE);
                let dropped = metrics.access_log_dropped();
                std::thread::Builder::new()
                    .name("access-log".to_owned())
                    .spawn(move || write_lines(&lines, output, &dropped))?;
                Some(queue)
            }
            None => None,
        };

        Ok(Self {
            destination: config.destination,
            agent: AtomicBool::new(config.filter.format == Format::Combined),
            filters: RwLock::new(Filters::node(config.filter)),
            ring: Mutex::new(VecDeque::with_capacity(RING_CAPACITY)),
            minute: Mutex::new([Bucket::default(); MINUTE]),
            metrics,
            started: unix_seconds(SystemTime::now()),
            writer,
            websockets: Mutex::new(BTreeMap::new()),
            next_websocket: AtomicU64::new(0),
            live: (0..LIVE_SHARDS)
                .map(|_| Mutex::new(HashMap::new()))
                .collect(),
            next_live: AtomicU64::new(0),
            lines: tokio::sync::broadcast::channel(FOLLOW_CAPACITY).0,
            finished: tokio::sync::broadcast::channel(FINISHED_CAPACITY).0,
        })
    }

    /// The filters in force.
    pub fn filters(&self) -> Filters {
        self.filters
            .read()
            .expect("access log filters poisoned")
            .clone()
    }

    /// Put new filters in force: every record completed from now on is
    /// written by them.
    pub fn set_filters(&self, filters: Filters) {
        self.agent.store(filters.wants_agent(), Ordering::Relaxed);
        *self.filters.write().expect("access log filters poisoned") = filters;
    }

    /// Change the filters in force in place, as one step, and return
    /// what `change` does.
    pub fn update_filters<T>(&self, change: impl FnOnce(&mut Filters) -> T) -> T {
        let mut filters = self.filters.write().expect("access log filters poisoned");
        let answer = change(&mut filters);
        self.agent.store(filters.wants_agent(), Ordering::Relaxed);
        answer
    }

    /// Whether a request's referrer and user agent are kept for its
    /// record: only while some record is written in the combined format.
    pub fn wants_agent(&self) -> bool {
        self.agent.load(Ordering::Relaxed) && matches!(self.destination, Destination::File(_))
    }

    /// The request metrics the records feed (section 11.1).
    pub fn metrics(&self) -> &Metrics {
        &self.metrics
    }

    /// Count a request as in flight for the application and release its
    /// record is labeled with, and list it (section 11.7), until the
    /// returned guard is dropped.
    pub fn begin(self: &Arc<Self>, record: &Record) -> InFlight {
        self.metrics.begin(&record.app, &record.release);
        let id = self.next_live.fetch_add(1, Ordering::Relaxed);
        let live = Arc::new(Live {
            started: Instant::now(),
            started_at: record.started,
            request_id: record.request_id.clone(),
            client: record.client,
            app: record.app.clone(),
            release: record.release.clone(),
            group: record.group.clone(),
            method: record.method.clone(),
            target: record.target.clone(),
            progress: Mutex::new(Progress::default()),
        });
        self.live[shard(id)]
            .lock()
            .expect("live requests poisoned")
            .insert(id, Arc::clone(&live));
        InFlight {
            log: Arc::clone(self),
            id,
            live,
        }
    }

    /// The requests in flight now, the oldest first (section 11.7).
    pub fn requests(&self) -> Vec<LiveRequest> {
        let now = Instant::now();
        let mut requests: Vec<LiveRequest> = self
            .live
            .iter()
            .flat_map(|shard| {
                shard
                    .lock()
                    .expect("live requests poisoned")
                    .values()
                    .map(|live| live.listed(now))
                    .collect::<Vec<_>>()
            })
            .collect();
        requests.sort_by_key(|request| std::cmp::Reverse(request.age));
        requests
    }

    /// Count a redirect hop (section 4.10) in the metrics of the
    /// application that answered it, without a line of its own: the
    /// final response's record carries every hop.
    pub fn record_hop(&self, record: &Record) {
        self.metrics.observe(record);
    }

    /// Keep a record and write it where the configuration says.
    pub fn record(&self, record: Record) {
        self.metrics.observe(&record);
        self.count(unix_seconds(SystemTime::now()), record.status);
        self.keep(record);
    }

    /// Write a record where the configuration says and keep it in the
    /// ring, without counting it as a request.
    fn keep(&self, mut record: Record) {
        // Section 11.2: the query string is kept, masked or dropped from
        // the record itself, so what is written, followed and kept in
        // memory are alike.

        let query = self
            .filters
            .read()
            .expect("access log filters poisoned")
            .query(&record);

        if query != Query::Keep {
            record.target = query.apply(&record.target);

            for redirect in &mut record.redirects {
                *redirect = query.apply(redirect);
            }
        }

        // Section 11.12: the watchers of finished requests get every
        // record, whatever the log itself shows; with none, this is one
        // check and nothing is sent.

        if self.is_watched() {
            let _ = self.finished.send(Arc::new(record.clone()));
        }

        if self.shows(&record) {
            self.write(&record);
        }

        // A follower that is behind by more than the channel holds skips
        // the lines it missed; no follower, and nothing is sent.

        if self.lines.receiver_count() > 0 {
            let _ = self.lines.send(json_line(&record));
        }

        let mut ring = self.ring.lock().expect("access log ring poisoned");

        if ring.len() == RING_CAPACITY {
            ring.pop_front();
        }

        ring.push_back(record);
    }

    /// A WebSocket's handshake, already recorded as its request, was
    /// accepted: list and count the socket until the returned guard is
    /// closed or dropped.
    pub fn open_websocket(self: &Arc<Self>, record: Record) -> WebSocket {
        let socket = Arc::new(Socket {
            record,
            opened: Instant::now(),
            opened_at: SystemTime::now(),
            received: AtomicU64::new(0),
            sent: AtomicU64::new(0),
            received_bytes: AtomicU64::new(0),
            sent_bytes: AtomicU64::new(0),
        });
        let id = self.next_websocket.fetch_add(1, Ordering::Relaxed);
        self.metrics.open_websocket(&socket.key());
        self.websockets
            .lock()
            .expect("websockets poisoned")
            .insert(id, Arc::clone(&socket));
        WebSocket {
            log: Arc::clone(self),
            id,
            socket,
            end: None,
        }
    }

    /// The WebSockets open now, the longest open first.
    pub fn websockets(&self) -> Vec<OpenWebSocket> {
        self.websockets
            .lock()
            .expect("websockets poisoned")
            .values()
            .map(|socket| socket.listed())
            .collect()
    }

    /// How many WebSockets are open, by application, release and group.
    pub fn websocket_counts(&self) -> BTreeMap<(String, String, String), usize> {
        let mut counts = BTreeMap::new();

        for socket in self
            .websockets
            .lock()
            .expect("websockets poisoned")
            .values()
        {
            let record = &socket.record;
            *counts
                .entry((
                    record.app.clone(),
                    record.release.clone(),
                    record.group.clone(),
                ))
                .or_default() += 1;
        }

        counts
    }

    fn count(&self, second: u64, status: u16) {
        let mut minute = self.minute.lock().expect("access log counters poisoned");
        let bucket = &mut minute[(second % MINUTE as u64) as usize];

        if bucket.second != second {
            *bucket = Bucket {
                second,
                requests: 0,
                errors: 0,
            };
        }

        bucket.requests += 1;

        if status >= 500 {
            bucket.errors += 1;
        }
    }

    /// Requests and errors over the last minute. Unlike `recent()`, this
    /// is exact at any rate: the counters are per second, not per record.
    pub fn last_minute(&self) -> Minute {
        self.minute_at(unix_seconds(SystemTime::now()))
    }

    fn minute_at(&self, now: u64) -> Minute {
        let since = now.saturating_sub(MINUTE as u64 - 1);
        let minute = self.minute.lock().expect("access log counters poisoned");
        let (requests, errors) = minute
            .iter()
            .filter(|bucket| bucket.second >= since && bucket.second <= now)
            .fold((0, 0), |(requests, errors), bucket| {
                (requests + bucket.requests, errors + bucket.errors)
            });
        Minute {
            requests,
            errors,
            seconds: (now.saturating_sub(self.started) + 1).clamp(1, MINUTE as u64),
        }
    }

    /// The file lines are appended to, when they go to one.
    pub fn file(&self) -> Option<&std::path::Path> {
        match &self.destination {
            Destination::File(path) => Some(path),
            _ => None,
        }
    }

    /// Open the file again by name, for section 11.3: after an external
    /// rotation has renamed the file, lines go to a new one at the path.
    /// Nothing happens when lines do not go to a file.
    ///
    /// The writer thread reopens it after the lines queued before, so
    /// this waits for them: call it where blocking is allowed.
    pub fn reopen(&self) -> io::Result<()> {
        let (Destination::File(_), Some(writer)) = (&self.destination, &self.writer) else {
            return Ok(());
        };

        let stopped = || io::Error::other("the access log's writer has stopped");
        let (answer, answered) = std::sync::mpsc::channel();
        writer
            .send(Message::Reopen(answer))
            .map_err(|_| stopped())?;
        answered.recv().map_err(|_| stopped())?
    }

    /// Wait until every line queued so far is written, as at the end of
    /// a run, but no longer than `within`, since a stalled destination
    /// may never take them; call it where blocking is allowed. Whether
    /// they were all written.
    pub fn flush(&self, within: Duration) -> bool {
        let Some(writer) = &self.writer else {
            return true;
        };

        // The queue may be full of lines still to write: the request to
        // answer waits for room, until the time is up.

        let deadline = Instant::now() + within;
        let (answer, answered) = std::sync::mpsc::channel();
        let mut message = Message::Flush(answer);

        loop {
            match writer.try_send(message) {
                Ok(()) => break,
                Err(std::sync::mpsc::TrySendError::Full(back)) if Instant::now() < deadline => {
                    message = back;
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => return false,
            }
        }

        answered
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .is_ok()
    }

    /// The most recent records as JSON lines, oldest first.
    pub fn recent_lines(&self, limit: usize) -> Vec<String> {
        self.recent(limit).iter().map(json_line).collect()
    }

    /// Every record from now on as its JSON line, for a follower.
    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<String> {
        self.lines.subscribe()
    }

    /// Every record from now on as it is kept, a request's when it
    /// finishes and a WebSocket's second when it closes, with what the access
    /// log's setting keeps of its query string (section 11.12).
    pub fn watch(&self) -> tokio::sync::broadcast::Receiver<Arc<Record>> {
        self.finished.subscribe()
    }

    /// Whether anyone is watching the finished requests.
    pub fn is_watched(&self) -> bool {
        self.finished.receiver_count() > 0
    }

    /// The most recent records, oldest first.
    pub fn recent(&self, limit: usize) -> Vec<Record> {
        let ring = self.ring.lock().expect("access log ring poisoned");
        ring.iter().rev().take(limit).rev().cloned().collect()
    }

    fn shows(&self, record: &Record) -> bool {
        if self.destination == Destination::Off {
            return false;
        }

        self.filters
            .read()
            .expect("access log filters poisoned")
            .shows(record)
    }

    /// Queue a record's line for the writer, or drop and count it when
    /// the writer is too far behind (section 11.2).
    fn write(&self, record: &Record) {
        let Some(writer) = &self.writer else {
            return;
        };

        // Section 11.8: a file takes JSON lines, the terminal the compact
        // line, or under muructl serve --log-format json the record
        // itself.

        let (line, file) = match &self.destination {
            Destination::File(_) => {
                // Section 11.2: the record's virtual host may have a
                // format and a file of its own. The combined format has
                // one line a request, so a WebSocket's closing record
                // is left to its handshake's line.

                let (format, file) = self
                    .filters
                    .read()
                    .expect("access log filters poisoned")
                    .target(record);

                match format {
                    Format::Json => (json_line(record), file),
                    Format::Combined if record.websocket.is_some() => return,
                    Format::Combined => (combined_line(record), file),
                }
            }
            _ if muru_common::log::json() => (
                muru_common::log::with_identity(json_line(record).replacen(
                    '{',
                    "{\"kind\":\"access\",",
                    1,
                )),
                None,
            ),
            _ => (text_line(record), None),
        };

        if let Err(std::sync::mpsc::TrySendError::Full(_)) =
            writer.try_send(Message::Line { line, file })
        {
            self.metrics.count_access_log_dropped();
        }
    }
}

/// What the writer thread is given.
enum Message {
    /// A line to write, to the file named or else the log's own
    /// destination.
    Line {
        line: String,
        file: Option<Arc<Path>>,
    },
    /// Open the file again by name, answering how it went.
    Reopen(std::sync::mpsc::Sender<io::Result<()>>),
    /// Answer once every line before this one is written.
    Flush(std::sync::mpsc::Sender<()>),
}

/// Where the writer thread writes.
enum Output {
    /// Standard error, as the process's log routes it.
    Terminal,
    /// A file, opened for appending, and its path for reopening.
    File { file: File, path: PathBuf },
    /// Another output whose every write first waits for the gate, which
    /// stands in for a stalled destination until the gate is dropped.
    #[cfg(test)]
    Held {
        inner: Box<Output>,
        gate: std::sync::mpsc::Receiver<()>,
    },
}

impl Output {
    /// Write what has been gathered; a destination that cannot be written
    /// to loses the lines and stops nothing.
    fn write(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }

        match self {
            Self::Terminal => muru_common::log::write(muru_common::log::Stream::Stderr, bytes),
            Self::File { file, .. } => {
                let _ = file.write_all(bytes);
            }
            #[cfg(test)]
            Self::Held { inner, gate } => {
                let _ = gate.recv();
                inner.write(bytes);
            }
        }
    }

    /// Open the file again by name (section 11.3).
    fn reopen(&mut self) -> io::Result<()> {
        if let Self::File { file, path } = self {
            *file = OpenOptions::new().create(true).append(true).open(&*path)?;
        }

        Ok(())
    }
}

/// The writer thread: gather what is waiting into one write, up to a
/// batch, so a busy log is a few large writes rather than one a request,
/// and say once writing resumes how many lines were dropped meanwhile.
fn write_lines(
    lines: &std::sync::mpsc::Receiver<Message>,
    mut output: Output,
    dropped: &AtomicU64,
) {
    let mut batch: Vec<u8> = Vec::with_capacity(WRITE_BATCH);
    let mut reported = 0;

    // Section 11.2: the files virtual hosts name for their own records,
    // each opened when a line first wants it and again after a reopen.

    let mut others: HashMap<Arc<Path>, Other> = HashMap::new();

    while let Ok(first) = lines.recv() {
        let mut next = Some(first);
        let mut gathered = 0;

        while let Some(message) = next.take() {
            match message {
                Message::Line { line, file: None } => {
                    gathered += line.len();
                    batch.extend_from_slice(line.as_bytes());
                }
                Message::Line {
                    line,
                    file: Some(path),
                } => {
                    gathered += line.len();
                    others
                        .entry(path)
                        .or_default()
                        .batch
                        .extend_from_slice(line.as_bytes());
                }
                Message::Reopen(answer) => {
                    output.write(&batch);
                    batch.clear();
                    write_others(&mut others);
                    others.clear();
                    let _ = answer.send(output.reopen());
                }
                Message::Flush(answer) => {
                    output.write(&batch);
                    batch.clear();
                    write_others(&mut others);
                    let _ = answer.send(());
                }
            }

            if gathered < WRITE_BATCH {
                next = lines.try_recv().ok();
            }
        }

        output.write(&batch);
        batch.clear();
        write_others(&mut others);
        let now = dropped.load(Ordering::Relaxed);

        if now > reported {
            muru_common::muru_eprintln!(
                "the access log dropped {} line{} while its writer was behind",
                now - reported,
                if now - reported == 1 { "" } else { "s" }
            );
            reported = now;
        }
    }
}

/// A file a virtual host names for its records: what is gathered for
/// it, and the file once it has been opened.
#[derive(Default)]
struct Other {
    batch: Vec<u8>,
    file: Option<File>,
}

/// Write what has been gathered for each virtual host's own file,
/// opening a file by name when it is first wanted. A file that cannot be
/// opened or written to loses the lines and stops nothing.
fn write_others(others: &mut HashMap<Arc<Path>, Other>) {
    for (path, other) in others.iter_mut() {
        if other.batch.is_empty() {
            continue;
        }

        if other.file.is_none() {
            other.file = OpenOptions::new().create(true).append(true).open(path).ok();
        }

        if let Some(file) = &mut other.file {
            let _ = file.write_all(&other.batch);
        }

        other.batch.clear();
    }
}

/// Whether a path matches a pattern where `*` matches any run of characters
/// and `?` exactly one.
pub fn glob_matches(pattern: &str, path: &str) -> bool {
    fn step(pattern: &[char], path: &[char]) -> bool {
        match pattern.split_first() {
            None => path.is_empty(),
            Some(('*', rest)) => (0..=path.len()).any(|skip| step(rest, &path[skip..])),
            Some(('?', rest)) => !path.is_empty() && step(rest, &path[1..]),
            Some((literal, rest)) => path.first() == Some(literal) && step(rest, &path[1..]),
        }
    }
    let pattern: Vec<char> = pattern.chars().collect();
    let path: Vec<char> = path.chars().collect();
    step(&pattern, &path)
}

/// The group and mount name left out of the compact form.
const DEFAULT: &str = "default";

/// The compact form: the time (section 11.8), status, method, target, bytes and
/// timings, then the group and mount when named, the worker and request
/// id.
fn text_line(record: &Record) -> String {
    let mut line = String::with_capacity(160);
    let time = muru_common::log::record_time(muru_common::log::Stream::Stderr, record.started);

    let total = if record.websocket.is_some() {
        format_lifetime(record.total)
    } else {
        format_duration(record.total)
    };
    let _ = write!(
        line,
        "{time} {} {} {} {} {total}",
        record.status,
        record.method,
        record.target,
        format_bytes(record.bytes),
    );

    if let Some(end) = &record.websocket {
        let _ = write!(
            line,
            " websocket=closed by={} code={} received={} sent={}",
            end.by, end.code, end.received, end.sent
        );
    } else if record.worker.is_some() {
        let _ = write!(
            line,
            " queue={} app={}",
            format_duration(record.queue),
            format_duration(record.application)
        );

        // Issue 1290: a request delayed inside the worker, for a
        // thread, the GIL or the event loop, stands out; the JSON line
        // has each phase.

        let delayed = record.phases.delayed();

        if delayed >= DELAY_SHOWN {
            let _ = write!(line, " delay={}", format_duration(delayed));
        }
    } else if !record.queue.is_zero() {
        let _ = write!(line, " queue={}", format_duration(record.queue));
    }

    if !record.reason.is_empty() {
        let _ = write!(line, " reason={}", record.reason);
    }

    if !record.redirects.is_empty() {
        let _ = write!(line, " redirects={}", record.redirects.join(","));
    }

    if !record.rewrites.is_empty() {
        let _ = write!(line, " rewrites={:?}", record.rewrites.join(", "));
    }

    if !record.group.is_empty() && record.group != DEFAULT {
        let _ = write!(line, " group={}", record.group);
    }

    if !record.mount.is_empty() && record.mount != DEFAULT {
        let _ = write!(line, " mount={}", record.mount);
    }

    if !record.client_class.is_empty() && record.client_class != DEFAULT {
        let _ = write!(line, " class={}", record.client_class);
    }

    // A request that came through a tunnel is marked with the address
    // its visitor had (sections 13.17 and 13.18).

    if crate::tunnel::names(&record.listener) {
        let _ = write!(line, " tunnel={}", record.client);
    }

    if let Some(worker) = record.worker {
        let _ = write!(line, " worker={worker}");
    }

    if record.retried {
        line.push_str(" retried=1");
    }

    if let Some(handoff) = record.handoff {
        let _ = write!(line, " handoff={handoff}");
    }

    let _ = writeln!(line, " id={}", record.request_id);
    line
}

/// The structured form, one JSON object per line. `listener` is the
/// name of the listener the request arrived on (issue 1338): its
/// address, `unix:` and the socket's path for a Unix socket listener,
/// or a tunnel listener's name, `tunnel` for a run's.
pub fn json_line(record: &Record) -> String {
    let (date, hours, minutes, seconds, millis) = civil(record.started);
    let mut line = String::with_capacity(320);
    let _ = write!(
        line,
        "{{\"time\":\"{date}T{hours:02}:{minutes:02}:{seconds:02}.{millis:03}Z\",\"request_id\":{},\"client\":{},\"app\":{},\"release\":{},\"host\":{},\"virtual_host\":{},\"group\":{},\"mount\":{},\"method\":{},\"target\":{},\"version\":{},\"listener\":{},\"status\":{},\"reason\":{},\"bytes\":{},\"worker\":{},\"retried\":{},\"queue_ms\":{:.3},\"app_ms\":{:.3},\"total_ms\":{:.3},\"snapshot\":{},\"redirects\":[{}],\"client_class\":{},\"websocket\":{},\"handoff\":{},\"connection\":{},\"connection_requests\":{}}}",
        json_string(&record.request_id),
        json_string(&record.client.to_string()),
        json_string(&record.app),
        json_string(&record.release),
        json_string(&record.host),
        json_string(&record.virtual_host),
        json_string(&record.group),
        json_string(&record.mount),
        json_string(&record.method),
        json_string(&record.target),
        json_string(&record.version),
        json_string(&record.listener),
        record.status,
        json_string(&record.reason),
        record.bytes,
        record
            .worker
            .map_or_else(|| "null".to_owned(), |worker| worker.to_string()),
        record.retried,
        millis_f64(record.queue),
        millis_f64(record.application),
        millis_f64(record.total),
        record.snapshot,
        record
            .redirects
            .iter()
            .map(|target| json_string(target))
            .collect::<Vec<_>>()
            .join(","),
        json_string(&record.client_class),
        record.websocket.as_ref().map_or_else(
            || "null".to_owned(),
            |end| format!(
                "{{\"event\":\"closed\",\"by\":{},\"code\":{},\"close\":{},\"received\":{},\"sent\":{},\"received_bytes\":{}}}",
                json_string(end.by),
                end.code,
                json_string(end.close),
                end.received,
                end.sent,
                end.received_bytes
            )
        ),
        record
            .handoff
            .map_or_else(|| "null".to_owned(), json_string),
        json_string(&record.connection),
        record.connection_requests,
    );

    // Section 4.23: the rules that rewrote the request, on a record
    // that has any.

    if !record.rewrites.is_empty() && line.ends_with('}') {
        line.pop();
        let rewrites = record
            .rewrites
            .iter()
            .map(|rewrite| json_string(rewrite))
            .collect::<Vec<_>>()
            .join(",");
        let _ = write!(line, ",\"rewrites\":[{rewrites}]}}");
    }

    // Issue 1290: where the request's time went, each phase null where
    // it does not apply, and what it waited for where its worker measures a wait.

    if line.ends_with('}') {
        line.pop();
        let millis = |time: Option<Duration>| {
            time.map_or_else(
                || "null".to_owned(),
                |time| format!("{:.3}", millis_f64(time)),
            )
        };

        for (name, time) in record.phases.named() {
            // A connection opened for the request is on its line only
            // then, below.

            if name != "connect" {
                let _ = write!(line, ",\"{name}_ms\":{}", millis(time));
            }
        }

        let _ = write!(
            line,
            ",\"gil_wait_ms\":{},\"gil_waits\":{},\"gc_pause_ms\":{},\"loop_held_ms\":{}}}",
            millis(record.waits.gil_wait),
            record
                .waits
                .gil_waits
                .map_or_else(|| "null".to_owned(), |waits| waits.to_string()),
            millis(record.waits.gc_pause),
            millis(record.waits.loop_held),
        );
    }

    // Issue 1293: the stretches that were the client's, null where they
    // were not measured.

    if line.ends_with('}') {
        line.pop();
        let millis = |time: Option<Duration>| {
            time.map_or_else(
                || "null".to_owned(),
                |time| format!("{:.3}", millis_f64(time)),
            )
        };
        let _ = write!(
            line,
            ",\"read_ms\":{},\"send_blocked_ms\":{}}}",
            millis(record.client_times.read),
            millis(record.client_times.send_blocked),
        );
    }

    // Issue 1408: the worker's application thread that ran the request,
    // null where none did.

    if line.ends_with('}') {
        line.pop();
        let thread = record
            .thread
            .map_or_else(|| "null".to_owned(), |thread| thread.to_string());
        let _ = write!(line, ",\"thread\":{thread}}}");
    }

    // Issue 1294: how long the request spent opening a connection to
    // its worker, on a record of one that did.

    if let Some(connect) = record.phases.connect.filter(|_| line.ends_with('}')) {
        line.pop();
        let _ = write!(line, ",\"connect_ms\":{:.3}}}", millis_f64(connect));
    }

    line.push('\n');
    line
}

/// The combined log format of Apache and nginx: the client, the time in
/// UTC, the request line, the status, the body bytes sent, the referrer
/// and the user agent. The identity and user fields are always `-`.
pub fn combined_line(record: &Record) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (date, hours, minutes, seconds, _) = civil(record.started);
    let date = date.to_string();
    let mut parts = date.splitn(3, '-');
    let year = parts.next().unwrap_or("1970");
    let month = parts
        .next()
        .and_then(|month| month.parse::<usize>().ok())
        .and_then(|month| MONTHS.get(month.wrapping_sub(1)))
        .unwrap_or(&"Jan");
    let day = parts.next().unwrap_or("01");
    let quoted = |text: Option<&str>| match text {
        Some(text) if !text.is_empty() => format!("\"{}\"", combined_escape(text)),
        _ => "\"-\"".to_owned(),
    };

    let bytes = if record.bytes == 0 {
        "-".to_owned()
    } else {
        record.bytes.to_string()
    };

    format!(
        "{} - - [{day}/{month}/{year}:{hours:02}:{minutes:02}:{seconds:02} +0000] \"{} {} {}\" {} {bytes} {} {}\n",
        record.client,
        combined_escape(&record.method),
        combined_escape(&record.target),
        combined_escape(&record.version),
        record.status,
        quoted(record.referer.as_deref()),
        quoted(record.user_agent.as_deref()),
    )
}

/// Text inside a quoted field of the combined format, as Apache writes
/// it: a quote and a backslash behind a backslash, and anything that is
/// not printable ASCII as `\xhh`.
fn combined_escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());

    for byte in text.bytes() {
        match byte {
            b'"' => escaped.push_str("\\\""),
            b'\\' => escaped.push_str("\\\\"),
            b' '..=b'~' => escaped.push(byte as char),
            _ => {
                let _ = write!(escaped, "\\x{byte:02x}");
            }
        }
    }

    escaped
}

fn millis_f64(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

/// Format a duration briefly: 0.9ms, 42ms, 1.50s.
pub fn format_duration(duration: Duration) -> String {
    let millis = millis_f64(duration);

    if millis >= 1000.0 {
        format!("{:.2}s", millis / 1000.0)
    } else if millis >= 10.0 {
        format!("{millis:.0}ms")
    } else {
        format!("{millis:.1}ms")
    }
}

/// Format how long something lasted that may run to hours, such as a
/// WebSocket: as `format_duration` under a minute, then 5m03s or 2h04m.
pub fn format_lifetime(duration: Duration) -> String {
    let seconds = duration.as_secs();

    if seconds < 60 {
        format_duration(duration)
    } else if seconds < 3600 {
        format!("{}m{:02}s", seconds / 60, seconds % 60)
    } else {
        format!("{}h{:02}m", seconds / 3600, (seconds % 3600) / 60)
    }
}

/// Format a byte count briefly: 512B, 20kB, 30.0MB.
pub fn format_bytes(count: u64) -> String {
    if count >= 10 * 1024 * 1024 {
        format!("{:.1}MB", count as f64 / (1024.0 * 1024.0))
    } else if count >= 10 * 1024 {
        format!("{:.0}kB", count as f64 / 1024.0)
    } else {
        format!("{count}B")
    }
}

/// The UTC date as YYYY-MM-DD, then hours, minutes, seconds and milliseconds.
pub fn civil(time: SystemTime) -> (String, u64, u64, u64, u64) {
    let since_epoch = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let seconds = since_epoch.as_secs();
    let millis = u64::from(since_epoch.subsec_millis());
    let days = seconds / 86_400;
    let (year, month, day) = civil_from_days(days as i64);
    (
        format!("{year:04}-{month:02}-{day:02}"),
        seconds / 3600 % 24,
        seconds / 60 % 60,
        seconds % 60,
        millis,
    )
}

/// Days since 1970-01-01 to a proleptic Gregorian date (Howard Hinnant's
/// algorithm).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

fn json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');

    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            control if (control as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", control as u32);
            }
            other => out.push(other),
        }
    }

    out.push('"');
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn the_workers_stretches_cross_the_link_on_its_response_head() {
        use muru_proto::worker::v1 as worker;
        use prost::Message as _;

        // What the worker writes, and what the edge reads of it.

        let written = worker::ResponseHead {
            status: 200,
            transit_us: Some(21),
            pickup_us: Some(34),
            gil_us: Some(0),
            prepare_us: Some(12),
            loop_us: None,
            handler_us: Some(50_000),
            head_sent_mono_ns: 5_000_000,
            ..Default::default()
        };
        let head = worker::ResponseHead::decode(written.encode_to_vec().as_slice())
            .expect("the head decodes");
        assert_eq!(head, written);

        let mut phases = Phases::default();
        phases.take_worker(&head, 5_040_000);

        assert_eq!(phases.transit, Some(Duration::from_micros(21)));
        assert_eq!(phases.pickup, Some(Duration::from_micros(34)));
        assert_eq!(phases.gil, Some(Duration::ZERO));
        assert_eq!(phases.prepare, Some(Duration::from_micros(12)));
        assert_eq!(phases.event_loop, None);
        assert_eq!(phases.handler, Some(Duration::from_millis(50)));
        assert_eq!(phases.returning, Some(Duration::from_micros(40)));
        assert_eq!(
            phases.in_worker(),
            Some(Duration::from_micros(21 + 34 + 12 + 50_000 + 40))
        );

        // The request head's own reading round-trips too.

        let request = worker::RequestHead {
            dispatched_mono_ns: 4_900_000,
            ..Default::default()
        };
        let read = worker::RequestHead::decode(request.encode_to_vec().as_slice())
            .expect("the head decodes");
        assert_eq!(read.dispatched_mono_ns, 4_900_000);
    }

    #[test]
    fn the_json_line_names_the_listener_the_request_arrived_on() {
        // Issue 1338: the name the request's record has, between the
        // version and the status, as `muructl debug request --json` has
        // it.

        let mut served = record("shop", 200, "/", Duration::from_millis(25));
        let line = json_line(&served);
        assert!(
            line.contains(
                ",\"version\":\"HTTP/1.1\",\"listener\":\"127.0.0.1:8080\",\"status\":200,"
            ),
            "{line}"
        );

        served.listener = "unix:/run/muru/l/http.sock".to_owned();
        let line = json_line(&served);
        let read: serde_json::Value = serde_json::from_str(&line).expect("a JSON line");
        assert_eq!(read["listener"], "unix:/run/muru/l/http.sock");

        served.listener = crate::tunnel::LISTENER.to_owned();
        assert!(json_line(&served).contains(",\"listener\":\"tunnel\","));
    }

    #[test]
    fn the_json_line_has_each_phase_and_wait_and_null_where_there_is_none() {
        let mut served = record("shop", 200, "/", Duration::from_millis(25));

        // A response with no phases, as one the edge made itself: every
        // field is there, and null.

        let line = json_line(&served);
        assert!(
            line.ends_with(
                ",\"edge_ms\":null,\"transit_ms\":null,\"pickup_ms\":null,\"gil_ms\":null,\
                 \"prepare_ms\":null,\"loop_ms\":null,\"handler_ms\":null,\"return_ms\":null,\
                 \"body_ms\":null,\"gil_wait_ms\":null,\"gil_waits\":null,\"gc_pause_ms\":null,\
                 \"loop_held_ms\":null,\"read_ms\":null,\"send_blocked_ms\":null,\"thread\":null}\n"
            ),
            "{line}"
        );

        // A WSGI request: no loop phase, and no wait for a loop.

        served.phases = Phases {
            edge: Some(Duration::from_micros(9)),
            connect: None,
            transit: Some(Duration::from_micros(21)),
            pickup: Some(Duration::from_micros(35)),
            gil: Some(Duration::from_micros(4_100)),
            prepare: Some(Duration::from_micros(12)),
            event_loop: None,
            handler: Some(Duration::from_millis(20)),
            returning: Some(Duration::from_micros(30)),
            body: Some(Duration::from_micros(250)),
        };
        served.waits = Waits {
            gil_wait: Some(Duration::from_micros(4_300)),
            gil_waits: Some(3),
            gc_pause: Some(Duration::ZERO),
            loop_held: None,
        };

        // Issue 1293: the head took 210 ms to arrive, and the response
        // went out in one piece.

        served.client_times = ClientTimes {
            read: Some(Duration::from_millis(210)),
            send_blocked: None,
        };

        // Issue 1408: it ran on the worker's fourth application thread.

        served.thread = Some(3);
        let line = json_line(&served);
        assert!(
            line.ends_with(
                ",\"edge_ms\":0.009,\"transit_ms\":0.021,\"pickup_ms\":0.035,\"gil_ms\":4.100,\
                 \"prepare_ms\":0.012,\"loop_ms\":null,\"handler_ms\":20.000,\"return_ms\":0.030,\
                 \"body_ms\":0.250,\"gil_wait_ms\":4.300,\"gil_waits\":3,\"gc_pause_ms\":0.000,\
                 \"loop_held_ms\":null,\"read_ms\":210.000,\"send_blocked_ms\":null,\"thread\":3}\n"
            ),
            "{line}"
        );
        assert!(
            serde_json::from_str::<serde_json::Value>(&line).is_ok(),
            "{line}"
        );

        // The older fields are as they were.

        assert!(line.contains("\"queue_ms\":0.000,\"app_ms\":"), "{line}");
    }

    #[test]
    fn the_compact_line_says_what_a_request_waited_inside_the_worker() {
        let mut served = record("shop", 200, "/", Duration::from_millis(25));
        assert!(!text_line(&served).contains("delay="));

        // A thread, the GIL and the event loop, added up.

        served.phases.pickup = Some(Duration::from_micros(40));
        served.phases.gil = Some(Duration::from_micros(4_100));
        served.phases.event_loop = Some(Duration::from_micros(2_000));
        let line = text_line(&served);
        assert!(line.contains(" app=0.0ms delay=6.1ms "), "{line}");

        // Under a tenth of a millisecond it is left out, and at one it
        // is shown.

        served.phases.gil = Some(Duration::from_micros(59));
        served.phases.event_loop = None;
        assert!(!text_line(&served).contains("delay="));
        served.phases.gil = Some(Duration::from_micros(60));
        assert!(text_line(&served).contains(" delay=0.1ms "));
    }

    #[test]
    fn a_request_that_opened_a_connection_says_so_on_its_json_line() {
        let mut opened = record("shop", 200, "/", Duration::from_millis(3));

        // A request that took a connection kept idle has no such field.

        assert!(!json_line(&opened).contains("connect_ms"));

        opened.phases.connect = Some(Duration::from_micros(412));
        let line = json_line(&opened);
        assert!(line.ends_with(",\"connect_ms\":0.412}\n"), "{line}");
    }

    #[test]
    fn what_a_request_waited_for_crosses_the_link_with_its_end() {
        use muru_proto::worker::v1 as worker;
        use prost::Message as _;

        let written = worker::End {
            gil_wait_us: Some(3_500),
            gil_waits: Some(4),
            gc_pause_us: Some(0),
            loop_held_us: None,
            ..Default::default()
        };
        let end = worker::End::decode(written.encode_to_vec().as_slice()).expect("the end decodes");
        assert_eq!(end, written);

        let mut waits = Waits::default();
        waits.take(&end);

        assert_eq!(waits.gil_wait, Some(Duration::from_micros(3_500)));
        assert_eq!(waits.gil_waits, Some(4));
        assert_eq!(waits.gc_pause, Some(Duration::ZERO));
        assert_eq!(waits.loop_held, None);

        // An END frame from a worker that says nothing of them, after a
        // TOTALS frame that did, leaves them as they were.

        waits.take(&worker::End::default());
        assert_eq!(waits.gil_waits, Some(4));

        let mut none = Waits::default();
        none.take(&worker::End::default());
        assert_eq!(none, Waits::default());
    }

    #[test]
    fn a_head_from_a_clock_that_reads_later_than_the_edges_has_no_return() {
        use muru_proto::worker::v1 as worker;

        // The worker's reading is after the edge's: not the same clock,
        // as for a worker in a time namespace of its own.

        let head = worker::ResponseHead {
            handler_us: Some(100),
            head_sent_mono_ns: 9_000_000,
            ..Default::default()
        };
        let mut phases = Phases::default();
        phases.take_worker(&head, 5_000_000);

        assert_eq!(phases.returning, None);
        assert_eq!(phases.handler, Some(Duration::from_micros(100)));

        // A worker from before the stretches says nothing of them.

        let mut phases = Phases::default();
        phases.take_worker(&worker::ResponseHead::default(), 5_000_000);
        assert_eq!(phases, Phases::default());
        assert_eq!(phases.in_worker(), None);
    }

    #[test]
    fn per_second_counters_sum_over_the_last_minute() {
        let log = AccessLog::new(Config {
            destination: Destination::Off,
            ..Config::default()
        })
        .expect("log");

        // Counted in time order, as they arrive: the second a minute before
        // `now` shares a bucket with `now` and is overwritten by it.

        let now = log.started + 10;
        log.count(now - 60, 200);
        log.count(now - 59, 500);
        log.count(now, 200);
        log.count(now, 503);
        let minute = log.minute_at(now);
        assert_eq!(minute.requests, 3, "the record a minute old has aged out");
        assert_eq!(minute.errors, 2);
        assert_eq!(minute.seconds, 11, "the log is eleven seconds old");
        assert_eq!(log.minute_at(log.started + 200).seconds, 60);
        assert_eq!(log.minute_at(log.started + 200).requests, 0);
    }

    #[test]
    fn globs() {
        assert!(glob_matches("/static/*", "/static/app.css"));
        assert!(glob_matches("/static/*", "/static/"));
        assert!(!glob_matches("/static/*", "/other"));
        assert!(glob_matches("*.png", "/images/logo.png"));
        assert!(glob_matches("/healthz", "/healthz"));
        assert!(!glob_matches("/healthz", "/healthz/x"));
        assert!(glob_matches("/item/?", "/item/7"));
        assert!(!glob_matches("/item/?", "/item/77"));
    }

    #[test]
    fn dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_000), (2022, 1, 8));
        assert_eq!(civil_from_days(20_750), (2026, 10, 24));
    }

    #[test]
    fn units() {
        assert_eq!(format_duration(Duration::from_micros(870)), "0.9ms");
        assert_eq!(format_duration(Duration::from_millis(42)), "42ms");
        assert_eq!(format_duration(Duration::from_millis(1500)), "1.50s");
        assert_eq!(format_lifetime(Duration::from_millis(1500)), "1.50s");
        assert_eq!(format_lifetime(Duration::from_secs(303)), "5m03s");
        assert_eq!(format_lifetime(Duration::from_secs(7440)), "2h04m");
        assert_eq!(format_bytes(512), "512B");
        assert_eq!(format_bytes(20 * 1024), "20kB");
        assert_eq!(format_bytes(30 * 1024 * 1024), "30.0MB");
    }

    pub(crate) fn record(app: &str, status: u16, target: &str, total: Duration) -> Record {
        Record {
            started: SystemTime::now(),
            request_id: "id".to_owned(),
            client: "127.0.0.1".parse().expect("address"),
            app: app.to_owned(),
            release: String::new(),
            host: String::new(),
            virtual_host: String::new(),
            referer: None,
            user_agent: None,
            group: DEFAULT.to_owned(),
            mount: DEFAULT.to_owned(),
            snapshot: 0,
            method: "GET".to_owned(),
            target: target.to_owned(),
            app_path: None,
            version: "HTTP/1.1".to_owned(),
            listener: "127.0.0.1:8080".to_owned(),
            status,
            reason: String::new(),
            bytes: 0,
            received: 0,
            worker: Some(0),
            thread: None,
            retried: false,
            queue: Duration::ZERO,
            application: Duration::ZERO,
            total,
            phases: Phases::default(),
            waits: Default::default(),
            client_times: Default::default(),
            redirects: Vec::new(),
            rewrites: Vec::new(),
            client_class: "default".to_owned(),
            websocket: None,
            handoff: None,
            connection: "01JCZ8X4R3T5V6W7Y8Z9A0B1C2".to_owned(),
            connection_requests: 1,
        }
    }

    #[test]
    fn errors_mode_shows_failures_and_slow_requests() {
        let log = AccessLog::new(Config {
            destination: Destination::Terminal,
            filter: Filter {
                mode: Mode::Errors,
                slow: Duration::from_millis(500),
                exclude: vec!["/health*".to_owned()],
                format: Format::Json,
                query: Query::Keep,
            },
        })
        .expect("no file to open");
        let quick = Duration::from_millis(10);
        let slow = Duration::from_millis(900);
        assert!(!log.shows(&record("", 200, "/", quick)));
        assert!(log.shows(&record("", 500, "/", quick)));
        assert!(log.shows(&record("", 200, "/", slow)));
        assert!(!log.shows(&record("", 500, "/healthz?x=1", slow)));
    }

    #[test]
    fn filters_are_swapped_whole_and_an_application_may_have_its_own() {
        let log = AccessLog::new(Config::default()).expect("no file to open");
        let quick = Duration::from_millis(10);
        assert!(log.shows(&record("shop", 200, "/", quick)));

        // The node's filter turns lines off, and one application keeps
        // its errors.

        let errors = Choice {
            mode: Some(Mode::Errors),
            ..Choice::default()
        };
        let mut filters = Filters::node(Filter {
            mode: Mode::Off,
            ..Filter::default()
        });
        filters.apps.insert("shop".to_owned(), errors.clone());
        log.set_filters(filters.clone());
        assert_eq!(log.filters(), filters);
        assert!(!log.shows(&record("blog", 500, "/", quick)));
        assert!(!log.shows(&record("shop", 200, "/", quick)));
        assert!(log.shows(&record("shop", 500, "/", quick)));

        // A virtual host chooses for its requests, key by key over the
        // node's, and an application's own choice is laid over its
        // host's. The paths each level leaves out add up.

        let on = |host: &str, app: &str, status: u16, target: &str, total: Duration| Record {
            virtual_host: host.to_owned(),
            ..record(app, status, target, total)
        };
        let three = Duration::from_secs(3);
        let mut layered = Filters::node(Filter {
            exclude: vec!["/healthz".to_owned()],
            ..Filter::default()
        });
        layered.hosts.insert(
            "intranet".to_owned(),
            Choice {
                mode: Some(Mode::Errors),
                slow: Some(Duration::from_secs(2)),
                exclude: vec!["/static/*".to_owned()],
                ..Choice::default()
            },
        );
        layered.apps.insert(
            "reports".to_owned(),
            Choice {
                slow: Some(Duration::from_secs(5)),
                exclude: vec!["/poll".to_owned()],
                ..Choice::default()
            },
        );
        layered.apps.insert(
            "wiki".to_owned(),
            Choice {
                mode: Some(Mode::On),
                ..Choice::default()
            },
        );
        log.set_filters(layered.clone());
        assert!(log.shows(&on("shop", "shop", 200, "/", quick)));
        assert!(!log.shows(&on("intranet", "home", 200, "/", quick)));
        assert!(log.shows(&on("intranet", "home", 500, "/", quick)));
        assert!(log.shows(&on("intranet", "home", 200, "/", three)));
        assert!(!log.shows(&on("intranet", "reports", 200, "/", three)));
        assert!(log.shows(&on("intranet", "wiki", 200, "/", quick)));
        assert!(!log.shows(&on("intranet", "home", 500, "/static/a.css", quick)));
        assert!(!log.shows(&on("intranet", "reports", 500, "/poll", quick)));
        assert!(!log.shows(&on("intranet", "wiki", 200, "/healthz", quick)));
        assert!(log.shows(&on("shop", "shop", 200, "/static/a.css", quick)));
        log.set_filters(filters.clone());

        // A snapshot carries the same, and one without a choice changes
        // nothing.

        let snapshot = muru_proto::edge::v1::Snapshot {
            access_log: Some(filters.node.to_message()),
            apps: vec![muru_proto::edge::v1::AppWorkers {
                app: "shop".to_owned(),
                access_log: Some(errors.to_message()),
                ..Default::default()
            }],
            hosts: vec![muru_proto::edge::v1::Host {
                name: "intranet".to_owned(),
                access_log: Some(layered.hosts["intranet"].to_message()),
                ..Default::default()
            }],
            ..Default::default()
        };
        filters
            .hosts
            .insert("intranet".to_owned(), layered.hosts["intranet"].clone());
        assert_eq!(Filters::from_snapshot(&snapshot), Some(filters));
        assert_eq!(
            Filters::from_snapshot(&muru_proto::edge::v1::Snapshot::default()),
            None
        );
    }

    #[test]
    fn the_combined_format_is_the_one_log_analyzers_read() {
        let request = Record {
            started: UNIX_EPOCH + Duration::from_secs(971_186_136),
            client: "203.0.113.9".parse().expect("address"),
            bytes: 2326,
            referer: Some("http://www.example.com/start.html".to_owned()),
            user_agent: Some("Mozilla/4.08 [en] \"quoted\" \\".to_owned()),
            ..record("shop", 200, "/apache_pb.gif?x=\u{e9}", Duration::ZERO)
        };
        assert_eq!(
            combined_line(&request),
            "203.0.113.9 - - [10/Oct/2000:13:55:36 +0000] \"GET /apache_pb.gif?x=\\xc3\\xa9 HTTP/1.1\" \
             200 2326 \"http://www.example.com/start.html\" \"Mozilla/4.08 [en] \\\"quoted\\\" \\\\\"\n"
        );

        // No body, referrer or user agent is a hyphen each.

        let bare = Record {
            started: UNIX_EPOCH,
            ..record("shop", 304, "/", Duration::ZERO)
        };
        assert_eq!(
            combined_line(&bare),
            "127.0.0.1 - - [01/Jan/1970:00:00:00 +0000] \"GET / HTTP/1.1\" 304 - \"-\" \"-\"\n"
        );
    }

    #[test]
    fn the_query_string_is_kept_masked_or_dropped_in_either_format() {
        let directory =
            std::env::temp_dir().join(format!("muru-access-query-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).expect("directory");
        let node = directory.join("access.log");
        let log = AccessLog::new(Config {
            destination: Destination::File(node.clone()),
            filter: Filter::default(),
        })
        .expect("log");

        // The node masks; each host that says otherwise replaces it, in
        // the format it writes.

        let mut filters = Filters::node(Filter {
            query: Query::Mask,
            ..Filter::default()
        });

        for (host, format, query) in [
            ("kept", Format::Json, Some(Query::Keep)),
            ("dropped", Format::Json, Some(Query::Drop)),
            ("combined-kept", Format::Combined, Some(Query::Keep)),
            ("combined-masked", Format::Combined, None),
            ("combined-dropped", Format::Combined, Some(Query::Drop)),
        ] {
            filters.hosts.insert(
                host.to_owned(),
                Choice {
                    format: Some(format),
                    query,
                    ..Choice::default()
                },
            );
        }

        log.set_filters(filters);

        let target = "/books?token=abc&page=2";
        let on = |host: &str| Record {
            virtual_host: host.to_owned(),
            redirects: vec!["/login?access_token=xyz&next=/".to_owned()],
            rewrites: Vec::new(),
            ..record("app", 200, target, Duration::ZERO)
        };

        for host in [
            "",
            "kept",
            "dropped",
            "combined-kept",
            "combined-masked",
            "combined-dropped",
        ] {
            log.record(on(host));
        }

        assert!(log.flush(Duration::from_secs(5)));
        let written = std::fs::read_to_string(&node).expect("the node's file");
        let lines: Vec<&str> = written.lines().collect();
        assert_eq!(lines.len(), 6, "{written}");

        let json = |line: &str| -> (String, Vec<String>) {
            let value: serde_json::Value = serde_json::from_str(line).expect("json");
            let redirects = value["redirects"]
                .as_array()
                .expect("redirects")
                .iter()
                .map(|redirect| redirect.as_str().expect("redirect").to_owned())
                .collect();
            (
                value["target"].as_str().expect("target").to_owned(),
                redirects,
            )
        };

        assert_eq!(
            json(lines[0]),
            (
                "/books?token=***&page=2".to_owned(),
                vec!["/login?access_token=***&next=/".to_owned()]
            )
        );
        assert_eq!(
            json(lines[1]),
            (
                target.to_owned(),
                vec!["/login?access_token=xyz&next=/".to_owned()]
            )
        );
        assert_eq!(
            json(lines[2]),
            ("/books".to_owned(), vec!["/login".to_owned()])
        );
        assert!(
            lines[3].contains("\"GET /books?token=abc&page=2 HTTP/1.1\""),
            "{}",
            lines[3]
        );
        assert!(
            lines[4].contains("\"GET /books?token=***&page=2 HTTP/1.1\""),
            "{}",
            lines[4]
        );
        assert!(lines[5].contains("\"GET /books HTTP/1.1\""), "{}", lines[5]);

        // What is kept in memory is what was written.

        assert_eq!(log.recent(1)[0].target, "/books");
        assert_eq!(log.recent(6)[0].target, "/books?token=***&page=2");
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_virtual_host_has_a_format_and_a_file_of_its_own() {
        let directory =
            std::env::temp_dir().join(format!("muru-access-hosts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).expect("directory");
        let node = directory.join("access.log");
        let shop = directory.join("shop.log");
        let log = AccessLog::new(Config {
            destination: Destination::File(node.clone()),
            filter: Filter::default(),
        })
        .expect("log");
        assert!(!log.wants_agent());

        let mut filters = Filters::node(Filter::default());
        filters.hosts.insert(
            "shop".to_owned(),
            Choice {
                format: Some(Format::Combined),
                file: Some(Arc::from(shop.as_path())),
                ..Choice::default()
            },
        );
        filters.hosts.insert(
            "blog".to_owned(),
            Choice {
                format: Some(Format::Combined),
                ..Choice::default()
            },
        );
        log.set_filters(filters);
        assert!(log.wants_agent());

        let on = |host: &str, target: &str| Record {
            virtual_host: host.to_owned(),
            ..record("app", 200, target, Duration::ZERO)
        };
        log.record(on("shop", "/in-shop"));
        log.record(on("blog", "/in-blog"));
        log.record(on("", "/in-none"));
        log.record(on("other", "/in-other"));
        assert!(log.flush(Duration::from_secs(5)));

        let own = std::fs::read_to_string(&shop).expect("the host's file");
        assert_eq!(own.lines().count(), 1);
        assert!(own.contains("\"GET /in-shop HTTP/1.1\" 200 -"), "{own}");

        // A host with a format alone is written to the node's file in
        // that format, beside the JSON records of the rest, which name
        // their virtual host.

        let rest = std::fs::read_to_string(&node).expect("the node's file");
        let lines: Vec<&str> = rest.lines().collect();
        assert_eq!(lines.len(), 3, "{rest}");
        assert!(lines[0].contains("\"GET /in-blog HTTP/1.1\""), "{rest}");
        assert!(lines[1].starts_with('{') && lines[1].contains("\"virtual_host\":\"\""));
        assert!(lines[2].contains("\"virtual_host\":\"other\""), "{rest}");

        // After a rotation the files are opened again by name.

        std::fs::rename(&shop, directory.join("shop.log.1")).expect("rename");
        log.reopen().expect("reopen");
        log.record(on("shop", "/after"));
        assert!(log.flush(Duration::from_secs(5)));
        let own = std::fs::read_to_string(&shop).expect("the host's file again");
        assert!(own.contains("/after") && !own.contains("/in-shop"), "{own}");
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_writer_that_is_behind_drops_and_counts_lines_but_holds_up_nothing() {
        let directory = std::env::temp_dir().join(format!("muru-access-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("directory");
        let path = directory.join("access.log");
        let _ = std::fs::remove_file(&path);
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .expect("file");
        let (release, gate) = std::sync::mpsc::channel();
        let held = Output::Held {
            inner: Box::new(Output::File {
                file,
                path: path.clone(),
            }),
            gate,
        };
        let config = Config {
            destination: Destination::File(path.clone()),
            filter: Filter::default(),
        };
        let log = AccessLog::with_output(config, Some(held)).expect("log");

        // More lines than the queue and a batch hold, with the writer
        // stalled: every record is taken at once, and the lines beyond
        // what the writer took and the queue holds are dropped.

        let started = Instant::now();
        let quick = Duration::from_millis(1);
        let total = WRITE_QUEUE + WRITE_BATCH / 10;

        for _ in 0..total {
            log.record(record("shop", 200, "/", quick));
        }

        assert!(
            started.elapsed() < Duration::from_secs(10),
            "nothing waited"
        );
        let dropped = log.metrics().access_log_dropped().load(Ordering::Relaxed) as usize;
        assert!(dropped > 0, "nothing dropped");
        assert_eq!(log.recent(1).len(), 1, "every record is still kept");

        // Released, the writer writes what it queued, and nothing else.

        drop(release);
        assert!(log.flush(Duration::from_secs(10)));
        let written = std::fs::read_to_string(&path).expect("log").lines().count();
        assert_eq!(written + dropped, total);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn the_newest_override_in_force_that_covers_a_record_decides() {
        let log = AccessLog::new(Config {
            destination: Destination::Terminal,
            filter: Filter {
                mode: Mode::Errors,
                exclude: vec!["/api/health".to_owned()],
                ..Filter::default()
            },
        })
        .expect("no file to open");
        let quick = Duration::from_millis(10);
        let later = SystemTime::now() + Duration::from_secs(60);
        let mut filters = log.filters();

        // Every request of shop's API, the excluded probe among them,
        // and nothing at all of blog's for a while; then a change that
        // has already ended, which is ignored.

        filters.overrides = vec![
            Override {
                mode: Mode::On,
                app: "shop".to_owned(),
                paths: vec!["/api/*".to_owned()],
                until: later,
            },
            Override {
                mode: Mode::Off,
                app: "blog".to_owned(),
                paths: Vec::new(),
                until: later,
            },
            Override {
                mode: Mode::Off,
                app: String::new(),
                paths: Vec::new(),
                until: SystemTime::now() - Duration::from_secs(1),
            },
        ];
        log.set_filters(filters.clone());
        assert!(log.shows(&record("shop", 200, "/api/items", quick)));
        assert!(log.shows(&record("shop", 200, "/api/health", quick)));
        assert!(!log.shows(&record("shop", 200, "/home", quick)));
        assert!(log.shows(&record("shop", 500, "/home", quick)));
        assert!(!log.shows(&record("blog", 500, "/", quick)));

        // The newest decides where two cover a record.

        filters.overrides.push(Override {
            mode: Mode::Errors,
            app: String::new(),
            paths: vec!["/api/*".to_owned()],
            until: later,
        });
        log.set_filters(filters.clone());
        assert!(!log.shows(&record("shop", 200, "/api/items", quick)));

        assert_eq!(
            filters.overrides[0].describe(),
            "every request of shop to /api/*"
        );
        assert!(Override::requested("loud", "", &[], Duration::from_secs(1)).is_err());
        assert!(Override::requested("on", "", &[], Duration::ZERO).is_err());

        let message = filters.overrides[0].to_message();
        assert_eq!(message.mode, "on");
        let back = Override::from_message(&message);
        assert_eq!(back.until_unix_ms(), filters.overrides[0].until_unix_ms());
    }
}
