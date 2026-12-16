//! The read-only dashboard (design specification section 10.7): for a
//! `muructl run`, workers, requests per second and latency over the last
//! minute, recent requests and logs; for the daemon, the node, its
//! applications and releases, hosts and routes, requests, events and
//! logs, with the same figures as JSON on the gateway paths. Pages are
//! rendered on the server from askama templates and refreshed by htmx
//! polling. htmx is vendored and embedded, so building needs only cargo.
//!
//! The caller provides a [`Source`] or a [`NodeSource`] that produces
//! fresh data for each request, and a [`History`] it records a point in
//! every second for the charts; this crate knows nothing about how the
//! figures are collected.

pub mod history;
pub mod inspect;
pub mod phasebar;
pub mod processes;
pub mod signin;

pub use history::{Breakdown, History, Point, Reading, Sampler};
pub use inspect::{DebugAnswer, DebugAsk, DebugSource, WorkerAnswer};
pub use processes::ProcessesSource;
pub use signin::Sessions;

use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use askama::Template;
use bytes::Bytes;
use http::header::{CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE};
use http::{Method, Request, Response, StatusCode};
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;

const HTMX: &[u8] = include_bytes!("../static/htmx.min.js");
const HTMX_SSE: &[u8] = include_bytes!("../static/sse.js");
const UPLOT_JS: &[u8] = include_bytes!("../static/uPlot.iife.min.js");
const UPLOT_CSS: &[u8] = include_bytes!("../static/uPlot.min.css");
const CHARTS_JS: &[u8] = include_bytes!("../static/charts.js");
const TIMES_JS: &[u8] = include_bytes!("../static/times.js");

/// The script that keeps each scrollable region's place across a live
/// refresh (issue 748).
const SCROLL_JS: &[u8] = include_bytes!("../static/scroll.js");

/// The script for the tooltips of the panels' spans tables on the request
/// page (issue 737), the one the toolbar carries, kept with the panels.
const PANELS_JS: &[u8] = include_bytes!("../../muru-edge/panels/tips.js");

/// A response body: whole, or a stream for Server-Sent Events.
type Body = UnsyncBoxBody<Bytes, Infallible>;

/// New events as they happen, for the events stream; the daemon gives
/// one, a development run has none.
pub type EventsSource = Arc<dyn Fn() -> tokio::sync::broadcast::Receiver<EventRow> + Send + Sync>;

/// Everything one rendering of the dashboard shows.
#[derive(Debug, Clone, Default)]
pub struct Data {
    /// The application name.
    pub app: String,
    /// The release as the worker pages name it, app@release.
    pub target: String,
    /// The current release number.
    pub release: u32,
    /// How long the run has been up, already formatted.
    pub uptime: String,
    /// The project directory the run serves, which the header names so
    /// that a tab on another run's dashboard is told apart (issue 750).
    pub project: String,
    /// When the run started, as a full UTC time.
    pub started: String,
    /// Whether this is a development run, which the header says.
    pub development: bool,
    /// The address the application is served on.
    pub listen: String,
    /// The HTTPS address, when TLS is on.
    pub https: Option<String>,
    /// The run's tunnel, as its address and state, when it has one:
    /// never an entry link.
    pub tunnel: Option<String>,
    /// Figures for the last minute.
    pub summary: Summary,
    /// One row per worker.
    pub workers: Vec<Worker>,
    /// Recent requests, newest first.
    pub requests: Vec<RequestRow>,
    /// The WebSockets open now.
    pub websockets: WebSocketsView,
    /// Recent log lines, oldest first.
    pub logs: Vec<LogLine>,
    /// Whether the run keeps request records, so each recent request
    /// links to its page (section 11.7).
    pub records: bool,
}

/// A log line with the time it starts with split off (section 11.8):
/// the page shows the time as the viewer's local clock, with the full
/// UTC time on hover.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct LogLine {
    /// The full UTC time, or empty for a line written without one.
    pub time: String,
    /// The rest of the line.
    pub text: String,
}

impl LogLine {
    /// Split a line as a log file holds it.
    pub fn parse(line: &str) -> Self {
        let (time, text) = muru_common::log::split_time(line);

        Self {
            time: time.unwrap_or_default().to_owned(),
            text: text.to_owned(),
        }
    }
}

/// Figures for the last minute, already formatted.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct Summary {
    /// Requests per second.
    pub rate: String,
    /// Median total time.
    pub p50: String,
    /// 95th percentile total time.
    pub p95: String,
    /// Responses with a 5xx status.
    pub errors: u64,
    /// Requests being handled right now, WebSockets not counted.
    pub in_flight: usize,
    /// WebSockets open right now.
    pub websockets: usize,
    /// What Muru itself added to a request, on average: the `edge`,
    /// `transit` and `return` phases (issue 1296). `-` with no request.
    pub muru: String,
    /// That as a share of the mean total time.
    pub muru_share: String,
    /// What a request spent waiting for a worker, on average: the
    /// `queue` phase.
    pub queued: String,
    /// That as a share of the mean total time.
    pub queued_share: String,
    /// What a request spent inside its worker before the application
    /// was called, on average: the `pickup`, `gil` and `loop` phases.
    pub delayed: String,
    /// That as a share of the mean total time.
    pub delayed_share: String,
    /// The share of the last minute's periods in which the cgroup's CPU
    /// quota stopped it, as a percentage; empty when it did not.
    pub throttled: String,
}

impl Summary {
    /// Fill in where the last minute's requests spent their time, from
    /// the history, and how much the cgroup's CPU quota stopped it,
    /// from the share of the last minute's periods (0 to 1).
    pub fn with_breakdown(mut self, breakdown: Option<Breakdown>, throttled: Option<f64>) -> Self {
        match breakdown {
            Some(breakdown) => {
                self.muru = history::describe_ms(breakdown.muru_ms);
                self.muru_share = breakdown.share(breakdown.muru_ms);
                self.queued = history::describe_ms(breakdown.queued_ms);
                self.queued_share = breakdown.share(breakdown.queued_ms);
                self.delayed = history::describe_ms(breakdown.delayed_ms);
                self.delayed_share = breakdown.share(breakdown.delayed_ms);
            }
            None => {
                self.muru = "-".to_owned();
                self.queued = "-".to_owned();
                self.delayed = "-".to_owned();
            }
        }

        // A share that rounds to nothing is not shown.

        self.throttled = throttled
            .filter(|share| *share >= 0.005)
            .map(|share| format!("{:.0}%", share * 100.0))
            .unwrap_or_default();
        self
    }
}

/// The WebSockets open now: counted by endpoint, and the longest open.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct WebSocketsView {
    /// How many are open.
    pub open: usize,
    /// Counted by endpoint, the most first.
    pub endpoints: Vec<EndpointRow>,
    /// The longest open, up to a limit.
    pub sockets: Vec<SocketRow>,
}

/// Open WebSockets of one endpoint: a path pattern where identifiers
/// are `{id}` and segments with many distinct values `*`.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct EndpointRow {
    /// The application.
    pub app: String,
    /// The path pattern.
    pub pattern: String,
    /// How many are open.
    pub open: usize,
}

/// One open WebSocket, already formatted.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct SocketRow {
    /// app@release, or a dash.
    pub release: String,
    /// The path.
    pub path: String,
    /// The client address.
    pub client: String,
    /// When it opened, in the full UTC form, which the page shows as the
    /// viewer's local clock.
    pub opened: String,
    /// How long it has been open.
    pub age: String,
    /// Messages received from the client.
    pub received: u64,
    /// Messages sent to the client.
    pub sent: u64,
    /// The worker index, or a dash.
    pub worker: String,
    /// The request id of its handshake.
    pub request_id: String,
}

impl Data {
    /// Whether any worker runs requests on threads, so the workers
    /// table has that column.
    pub fn has_threads(&self) -> bool {
        self.workers.iter().any(|worker| worker.threads.is_some())
    }

    /// Whether any worker has an event loop, so the workers table has
    /// that column.
    pub fn has_event_loop(&self) -> bool {
        self.workers
            .iter()
            .any(|worker| worker.event_loop.is_some())
    }
}

/// One worker's row.
#[derive(Debug, Clone)]
pub struct Worker {
    /// The worker's index.
    pub index: usize,
    /// The link socket it listens on.
    pub link: String,
    /// Requests it can handle at once, on both sides together.
    pub slots: usize,
    /// Slots busy now: handling a request, or holding an open WebSocket
    /// on a mount that does not bound its sockets apart from them.
    pub busy: usize,
    /// Its threads, when requests run on them.
    pub threads: Option<SlotSide>,
    /// Its event loop, when it has one.
    pub event_loop: Option<SlotSide>,
}

/// One side of a worker or of a release's workers, its threads or its
/// event loop: a request is held against the side that runs it, so each
/// has its own slots and its own busy ones.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct SlotSide {
    /// Slots holding a request, or an open WebSocket.
    pub busy: usize,
    /// Slots in all.
    pub slots: usize,
}

impl SlotSide {
    /// The side with these busy slots of these slots; none without slots,
    /// which is a side the workers do not have.
    pub fn of(busy: usize, slots: usize) -> Option<Self> {
        (slots > 0).then_some(Self { busy, slots })
    }
}

impl std::fmt::Display for SlotSide {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}/{}", self.busy, self.slots)
    }
}

/// A side as a table cell: its busy slots of its slots, `3/4`, or a dash
/// for a row without that side.
pub fn side_cell(side: &Option<SlotSide>) -> String {
    side.map_or_else(|| "-".to_owned(), |side| side.to_string())
}

/// One recent request, already formatted.
#[derive(Debug, Clone, Default)]
pub struct RequestRow {
    /// When the request arrived, in full UTC; the page shows the viewer's
    /// local clock.
    pub time: String,
    /// The status code.
    pub status: u16,
    /// The first digit of the status, for colouring.
    pub status_class: u16,
    /// The edge's reason, when it generated the response.
    pub reason: String,
    /// The HTTP method.
    pub method: String,
    /// The path and query.
    pub target: String,
    /// Body bytes sent, formatted.
    pub bytes: String,
    /// Total time, formatted.
    pub total: String,
    /// Where the time went, as a bar of its phases.
    pub bar: phasebar::PhaseBar,
    /// The worker index, or a dash.
    pub worker: String,
    /// The request identifier.
    pub request_id: String,
    /// The client's address, for a request that came through the run's
    /// tunnel, which the row is marked for.
    pub tunnel: Option<String>,
}

/// Produces the data for one rendering.
pub type Source = Arc<dyn Fn() -> Data + Send + Sync>;

/// One request's record, with its panels drawn and sanitised (section
/// 11.7), for the request page and its JSON.
#[derive(Debug, Clone)]
pub struct RequestView {
    /// The request's ID.
    pub request_id: String,
    /// The method, target and status in a line, for the page's heading.
    pub summary: String,
    /// The response has not ended yet.
    pub in_progress: bool,
    /// The record, as `muructl debug request --json` prints it.
    pub json: serde_json::Value,
    /// The panels, in order.
    pub panels: Vec<PanelView>,
    /// The classes the panels use.
    pub stylesheet: &'static str,
}

/// One panel of a request page, already drawn and sanitised.
#[derive(Debug, Clone)]
pub struct PanelView {
    /// The panel's name, for its element's id.
    pub name: String,
    /// The panel's title.
    pub title: String,
    /// The panel's HTML, which the sanitiser has passed.
    pub html: String,
}

/// Looks a request's record up by its ID: the record, or a sentence
/// saying why there is none.
pub type RequestSource = Arc<dyn Fn(&str) -> Result<RequestView, String> + Send + Sync>;

/// A boxed future, as the daemon's sources return.
pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// Produces the daemon dashboard's data for one rendering, or none when
/// the daemon is stopping.
pub type NodeSource = Arc<dyn Fn() -> BoxFuture<Option<NodeData>> + Send + Sync>;

/// Produces the Prometheus text exposition for the daemon's `/metrics`,
/// or none when the daemon is stopping.
pub type NodeMetricsSource = Arc<dyn Fn() -> BoxFuture<Option<String>> + Send + Sync>;

/// Everything the daemon's dashboard shows.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct NodeData {
    /// The daemon's version.
    pub version: String,
    /// The daemon's pid.
    pub pid: u32,
    /// How long the daemon has been up, already formatted.
    pub uptime: String,
    /// The addresses the edge serves, as URLs.
    pub listeners: Vec<String>,
    /// The named tunnels, each as its name and where its agent stands.
    pub tunnels: Vec<String>,
    /// The edge process's pid.
    pub edge_pid: u32,
    /// The routing snapshot in force.
    pub snapshot_version: u64,
    /// Where metrics are served, when they are.
    pub metrics: Option<String>,
    /// Figures for the last minute.
    pub summary: Summary,
    /// Applications with their releases.
    pub apps: Vec<AppRow>,
    /// Virtual hosts.
    pub hosts: Vec<HostRow>,
    /// Routes.
    pub routes: Vec<RouteRow>,
    /// Where the last minute's requests of each worker group spent their
    /// time; the groups that completed any.
    pub latency: Vec<LatencyRow>,
    /// Each running release's worker groups as the autoscaler sees them
    /// (sections 7.3 and 7.4).
    pub scaling: Vec<ScalingRow>,
    /// Rollouts, those under way first, then the latest ended ones
    /// (section 9.3).
    pub rollouts: Vec<RolloutRow>,
    /// The services the daemon keeps running (section 9.17).
    pub services: Vec<ServiceRow>,
    /// Recent requests, newest first.
    pub requests: Vec<NodeRequestRow>,
    /// The WebSockets open now.
    pub websockets: WebSocketsView,
    /// Recent events, newest first.
    pub events: Vec<EventRow>,
    /// The tail of each serving release's log.
    pub logs: Vec<LogPanel>,
}

impl NodeData {
    /// Whether any application has an address to show.
    pub fn has_urls(&self) -> bool {
        self.apps.iter().any(|app| !app.urls.is_empty())
    }

    /// Whether any release's workers run requests on threads, so the
    /// releases table has that column.
    pub fn has_threads(&self) -> bool {
        self.releases().any(|release| release.threads.is_some())
    }

    /// Whether any release's workers have an event loop, so the
    /// releases table has that column.
    pub fn has_event_loop(&self) -> bool {
        self.releases().any(|release| release.event_loop.is_some())
    }

    /// Whether any release's metadata says where its code came from, so
    /// the releases table has that column (section 9.14).
    pub fn has_origins(&self) -> bool {
        self.releases().any(ReleaseRow::has_origin)
    }

    /// Whether any group handed requests from ASGI to WSGI, so the
    /// scaling table has the column for their wait.
    pub fn has_handoff_wait(&self) -> bool {
        self.scaling.iter().any(|row| row.handoff_wait.is_some())
    }

    fn releases(&self) -> impl Iterator<Item = &ReleaseRow> {
        self.apps.iter().flat_map(|app| app.releases.iter())
    }
}

/// An application and its releases.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct AppRow {
    /// The name.
    pub name: String,
    /// The release traffic goes to, or empty.
    pub current: String,
    /// The release a rollback restores, or empty.
    pub previous: String,
    /// When maintenance mode began, in the full UTC form shown as the
    /// viewer's local clock, or empty when it is off (section 4.12).
    pub maintenance_since: String,
    /// The active overlay that put it in maintenance, or empty when
    /// `muructl maintenance` did or it is off (issue 757).
    pub maintenance_overlay: String,
    /// Its releases, newest first.
    pub releases: Vec<ReleaseRow>,
    /// Where it can be reached, best first, as `muructl open --list`
    /// gives it.
    pub urls: Vec<String>,
}

/// One worker group's requests of the last minute: how many, how long
/// they took and where the time went, each figure formatted.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct LatencyRow {
    /// app@release.
    pub release: String,
    /// The group.
    pub group: String,
    /// Requests completed per second.
    pub rate: String,
    /// 95th percentile total time.
    pub p95: String,
    /// Mean time per request at the edge before the wait for a worker.
    pub edge: String,
    /// Mean wait for a worker's slot.
    pub queue: String,
    /// Mean wait for a thread of the worker.
    pub pickup: String,
    /// Mean wait of that thread for the GIL.
    pub gil: String,
    /// Mean wait for the event loop to run the request's task.
    pub event_loop: String,
    /// Mean time in the application until the response's head.
    pub handler: String,
    /// What Muru itself adds, as a share of the mean total: the edge
    /// and the crossings to the worker and back.
    pub muru_share: String,
}

/// One worker group of a running release, as the autoscaler sees it.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct ScalingRow {
    /// app@release.
    pub release: String,
    /// The application.
    pub app: String,
    /// The release's id.
    pub id: String,
    /// The group.
    pub group: String,
    /// Whether an operator has pinned its count.
    pub pinned: bool,
    /// Whether the release is ready without the group (ADR 0033).
    pub optional: bool,
    /// Workers ready, and the count being reached while they differ.
    pub workers: String,
    /// The policy as one phrase.
    pub policy: String,
    /// CPU per wall second as a share of what a worker can use,
    /// formatted, or a dash.
    pub cpu: String,
    /// The share of the workers' time spent in garbage collection,
    /// formatted, or a dash.
    pub gc: String,
    /// The 95th percentile GIL wait, formatted, or a dash.
    pub gil_wait: String,
    /// The 95th percentile event loop lag, formatted, or a dash.
    pub loop_lag: String,
    /// The 95th percentile wait for a thread of the requests handed
    /// from ASGI to WSGI, formatted; none for a group that handed none.
    pub handoff_wait: Option<String>,
    /// The bottleneck in words.
    pub diagnosis: String,
    /// The tuning it suggests, or empty.
    pub advice: String,
    /// The last decision and how long ago, or empty.
    pub last_decision: String,
}

/// One service.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct ServiceRow {
    /// Its name.
    pub name: String,
    /// The least healthy of its instances' states.
    pub state: String,
    /// The instances running over those declared, as `3/4`.
    pub up: String,
    /// The pid of a service of one instance; empty otherwise.
    pub pid: String,
    /// When it came to be in its state, in the full UTC form, shown as
    /// the viewer's local clock.
    pub since: String,
    /// The starts that followed an exit the program made.
    pub restarts: u64,
    /// Its command.
    pub command: String,
}

/// One rollout.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct RolloutRow {
    /// The application.
    pub app: String,
    /// The rollout's id.
    pub id: String,
    /// The release gaining traffic.
    pub candidate: String,
    /// The release that served when it began.
    pub baseline: String,
    /// Its state: running, paused, awaiting_approval, promoted or
    /// rolled_back.
    pub state: String,
    /// The candidate's share in force, in percent.
    pub percent: u32,
    /// What it is doing, or why it ended.
    pub message: String,
    /// When it last changed, in the full UTC form, shown as the viewer's
    /// local clock.
    pub updated: String,
}

/// One release.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct ReleaseRow {
    /// The release id.
    pub id: String,
    /// Its state, as section 9.1 names it.
    pub state: String,
    /// Whether traffic goes to it.
    pub serving: bool,
    /// Why it failed, or what it is doing.
    pub message: String,
    /// Workers listening.
    pub workers: usize,
    /// Slots handling a request or holding a WebSocket.
    pub slots_busy: usize,
    /// WebSockets open, each holding a slot.
    pub websockets: usize,
    /// Slots in all, on both sides together.
    pub slots_total: usize,
    /// Its workers' threads, when requests run on them.
    pub threads: Option<SlotSide>,
    /// Its workers' event loops, when they have one.
    pub event_loop: Option<SlotSide>,
    /// Requests waiting for a slot.
    pub waiting: usize,
    /// When it was created, in the full UTC form, shown as the viewer's
    /// local clock.
    pub created: String,
    /// Whether it is a development detour (section 9.13), which a run
    /// holds open rather than the daemon running it.
    pub detour: bool,
    /// Section 9.14: the commit its metadata names, shortened, with `+`
    /// when its checkout had changes; empty for none.
    pub commit: String,
    /// The branch or tag its metadata names, shortened; empty for none.
    pub git_ref: String,
    /// The link its metadata gives, an http or https URL; empty for none.
    pub url: String,
    /// The description its metadata gives; empty for none.
    pub description: String,
}

impl ReleaseRow {
    /// Whether the row has anything of its metadata to show.
    pub fn has_origin(&self) -> bool {
        !self.commit.is_empty()
            || !self.git_ref.is_empty()
            || !self.url.is_empty()
            || !self.description.is_empty()
    }
}

/// A virtual host.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct HostRow {
    /// The host's name.
    pub name: String,
    /// The names it answers to.
    pub names: Vec<String>,
    /// The listeners it is served on; every listener when empty.
    pub listeners: Vec<String>,
    /// Whether it has a certificate.
    pub tls: bool,
    /// Whether it is the default host.
    pub default: bool,
    /// When maintenance mode began for the host, in the full UTC form
    /// shown as the viewer's local clock, or empty when it is off.
    pub maintenance_since: String,
}

/// A route.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct RouteRow {
    /// The host.
    pub host: String,
    /// The path prefix.
    pub path: String,
    /// The application.
    pub app: String,
}

/// One recent request under the daemon, already formatted.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct NodeRequestRow {
    /// When the request arrived, in full UTC; the page shows the viewer's
    /// local clock.
    pub time: String,
    /// The status code.
    pub status: u16,
    /// The first digit of the status, for colouring.
    pub status_class: u16,
    /// The edge's reason, when it generated the response.
    pub reason: String,
    /// The HTTP method.
    pub method: String,
    /// The path and query.
    pub target: String,
    /// app@release, or a dash.
    pub release: String,
    /// The host.
    pub host: String,
    /// Body bytes sent, formatted.
    pub bytes: String,
    /// Total time, formatted.
    pub total: String,
    /// Queue wait, formatted.
    pub queue: String,
    /// Application time, formatted.
    pub application: String,
    /// Where the time went, as a bar of its phases, which the page
    /// draws; the JSON has the times above.
    #[serde(skip)]
    pub bar: phasebar::PhaseBar,
    /// The worker index, or a dash.
    pub worker: String,
    /// The request identifier.
    pub request_id: String,
}

/// One event.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct EventRow {
    /// The sequence number.
    pub sequence: u64,
    /// When the request arrived, in full UTC; the page shows the viewer's
    /// local clock.
    pub time: String,
    /// info, notice, warning or error.
    pub level: String,
    /// The type, such as release.ready.
    pub kind: String,
    /// What it is about.
    pub subject: String,
    /// The sentence.
    pub message: String,
}

/// The tail of one release's log.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct LogPanel {
    /// The application.
    pub app: String,
    /// The release.
    pub release: String,
    /// The last lines, oldest first.
    pub lines: Vec<LogLine>,
}

/// An uptime as `1h 2m`, `3m 4s` or `5s`.
pub fn uptime(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();

    if seconds >= 3600 {
        format!("{}h {}m", seconds / 3600, seconds % 3600 / 60)
    } else if seconds >= 60 {
        format!("{}m {}s", seconds / 60, seconds % 60)
    } else {
        format!("{seconds}s")
    }
}

/// Produces the Prometheus text exposition for `/metrics` (section 11.1),
/// asked for at each scrape.
pub type MetricsSource = Arc<dyn Fn() -> BoxFuture<String> + Send + Sync>;

/// The content type of the Prometheus text exposition.
pub const METRICS_CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

#[derive(Template)]
#[template(path = "index.html")]
struct IndexPage<'a> {
    data: &'a Data,
}

#[derive(Template)]
#[template(path = "overview.html")]
struct OverviewFragment<'a> {
    data: &'a Data,
}

#[derive(Template)]
#[template(path = "requests.html")]
struct RequestsFragment<'a> {
    data: &'a Data,
}

#[derive(Template)]
#[template(path = "logs.html")]
struct LogsFragment<'a> {
    data: &'a Data,
}

#[derive(Template)]
#[template(path = "request.html")]
struct RequestPage<'a> {
    app: &'a str,
    /// The run's project directory and start, as the front page has them.
    project: &'a str,
    started: &'a str,
    request_id: &'a str,
    view: Option<&'a RequestView>,
    /// Why there is no record, when there is none.
    error: &'a str,
}

#[derive(Template)]
#[template(path = "node.html")]
struct NodePage<'a> {
    data: &'a NodeData,
}

#[derive(Template)]
#[template(path = "node_overview.html")]
struct NodeOverviewFragment<'a> {
    data: &'a NodeData,
}

#[derive(Template)]
#[template(path = "node_requests.html")]
struct NodeRequestsFragment<'a> {
    data: &'a NodeData,
}

#[derive(Template)]
#[template(path = "node_events.html")]
struct NodeEventsFragment<'a> {
    data: &'a NodeData,
}

#[derive(Template)]
#[template(path = "node_logs.html")]
struct NodeLogsFragment<'a> {
    data: &'a NodeData,
}

#[derive(Template)]
#[template(path = "node_event_row.html")]
struct NodeEventRow<'a> {
    event: &'a EventRow,
}

#[derive(Template)]
#[template(path = "workers.html")]
struct WorkersPage<'a> {
    /// app@release.
    release: &'a str,
    /// What the page the dashboard opens on is called: daemon, or run.
    home: &'a str,
    status: &'a [inspect::StatusRow],
    /// What holds the release's groups back, a line each.
    diagnoses: &'a [String],
    /// Why the workers could not be asked, or empty.
    error: &'a str,
}

#[derive(Template)]
#[template(path = "worker.html")]
struct WorkerPage<'a> {
    release: &'a str,
    /// What the page the dashboard opens on is called: daemon, or run.
    home: &'a str,
    /// The worker's name, as worker= gives it.
    worker: &'a str,
    status: &'a [inspect::StatusRow],
    diagnoses: &'a [String],
    error: &'a str,
}

#[derive(Template)]
#[template(path = "workers_status.html")]
struct WorkersStatusFragment<'a> {
    release: &'a str,
    status: &'a [inspect::StatusRow],
    diagnoses: &'a [String],
    error: &'a str,
}

#[derive(Template)]
#[template(path = "workers_stacks.html")]
struct WorkersStacksFragment<'a> {
    stacks: &'a [inspect::StackView],
    failures: &'a [inspect::WorkerFailure],
    error: &'a str,
}

#[derive(Template)]
#[template(path = "workers_tasks.html")]
struct WorkersTasksFragment<'a> {
    tasks: &'a [inspect::TasksView],
    error: &'a str,
}

#[derive(Template)]
#[template(path = "workers_memory.html")]
struct WorkersMemoryFragment<'a> {
    memory: &'a [inspect::MemoryView],
    error: &'a str,
}

/// Take note of a failed accept on the dashboard's listener, as every
/// listener of Muru's does (design specification section 4.18, issue
/// 1356): a failure of the one connection or a shortage of descriptors
/// or memory is logged, no more often than every ten seconds, and
/// accepting goes on, after a pause for a shortage. The error comes back
/// when it is the listening socket's own.
async fn accept_failed(
    error: std::io::Error,
    failures: &mut muru_common::accept::Failures,
) -> std::io::Result<()> {
    let Some(retry) = failures.failed(&error) else {
        return Err(error);
    };

    if let Some(report) = retry.report {
        tracing::warn!("a connection to the dashboard could not be accepted: {report}");
    }

    if let Some(pause) = retry.pause {
        tokio::time::sleep(pause).await;
    }

    Ok(())
}

/// Serve the dashboard on a bound listener until the task is dropped.
/// `history` holds the points the charts draw.
pub async fn serve(
    listener: TcpListener,
    source: Source,
    metrics: MetricsSource,
    history: Arc<History>,
    debug: DebugSource,
    processes: ProcessesSource,
    requests: RequestSource,
) -> anyhow::Result<()> {
    let mut failures = muru_common::accept::Failures::new();

    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(error) => {
                accept_failed(error, &mut failures).await?;
                continue;
            }
        };

        let source = Arc::clone(&source);
        let metrics = Arc::clone(&metrics);
        let history = Arc::clone(&history);
        let debug = Arc::clone(&debug);
        let processes = Arc::clone(&processes);
        let requests = Arc::clone(&requests);
        tokio::spawn(async move {
            let service = service_fn(move |request| {
                let source = Arc::clone(&source);
                let metrics = Arc::clone(&metrics);
                let history = Arc::clone(&history);
                let debug = Arc::clone(&debug);
                let processes = Arc::clone(&processes);
                let requests = Arc::clone(&requests);
                async move {
                    let sources = RunSources {
                        source: &source,
                        metrics: &metrics,
                        history: &history,
                        debug: &debug,
                        processes: &processes,
                        requests: &requests,
                    };
                    Ok::<_, Infallible>(respond(&request, sources).await)
                }
            });
            if let Err(error) = http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .await
            {
                tracing::debug!(%error, "dashboard connection ended with an error");
            }
        });
    }
}

/// Bind the dashboard on an address.
pub async fn bind(address: SocketAddr) -> anyhow::Result<TcpListener> {
    Ok(TcpListener::bind(address).await?)
}

/// What a development run's dashboard reads from.
struct RunSources<'a> {
    source: &'a Source,
    metrics: &'a MetricsSource,
    history: &'a Arc<History>,
    debug: &'a DebugSource,
    processes: &'a ProcessesSource,
    requests: &'a RequestSource,
}

async fn respond(request: &Request<Incoming>, sources: RunSources<'_>) -> Response<Body> {
    let RunSources {
        source,
        metrics,
        history,
        debug,
        processes,
        requests,
    } = sources;

    if request.method() != Method::GET && request.method() != Method::HEAD {
        return plain(StatusCode::METHOD_NOT_ALLOWED, "only GET is served\n");
    }

    if let Some(response) = asset_path(request.uri().path()) {
        return response;
    }

    if let Some(response) = history_paths(request, history) {
        return response;
    }

    // Section 13.1: the worker pages, as the daemon's dashboard has them.

    if let Some(response) = inspect_paths(request, debug, processes, "run").await {
        return response;
    }

    if let Some(response) = processes_paths(request.uri().path(), processes, false).await {
        return response;
    }

    if let Some(response) = request_paths(request.uri().path(), source, requests) {
        return response;
    }

    match request.uri().path() {
        "/metrics" => metrics_response(metrics().await),
        "/" => page(IndexPage { data: &source() }.render()),
        "/fragment/overview" => page(OverviewFragment { data: &source() }.render()),
        "/fragment/requests" => page(RequestsFragment { data: &source() }.render()),
        "/fragment/logs" => page(LogsFragment { data: &source() }.render()),
        "/v1/websockets" => json(&source().websockets),
        _ => plain(StatusCode::NOT_FOUND, "not found\n"),
    }
}

/// The embedded assets, which both dashboards serve to anyone: they are
/// the vendored libraries and the charts' script, nothing of the node's.
fn asset_path(path: &str) -> Option<Response<Body>> {
    Some(match path {
        "/static/htmx.min.js" => asset(HTMX, "text/javascript"),
        "/static/sse.js" => asset(HTMX_SSE, "text/javascript"),
        "/static/uplot.min.js" => asset(UPLOT_JS, "text/javascript"),
        "/static/uplot.min.css" => asset(UPLOT_CSS, "text/css"),
        "/static/charts.js" => asset(CHARTS_JS, "text/javascript"),
        "/static/times.js" => asset(TIMES_JS, "text/javascript"),
        "/static/scroll.js" => asset(SCROLL_JS, "text/javascript"),
        "/static/panels.js" => asset(PANELS_JS, "text/javascript"),
        _ => return None,
    })
}

/// The history and its stream, which both dashboards serve the same way.
fn history_paths(request: &Request<Incoming>, history: &Arc<History>) -> Option<Response<Body>> {
    Some(match request.uri().path() {
        "/v1/history" => {
            let daily = request
                .uri()
                .query()
                .is_some_and(|query| query.split('&').any(|pair| pair == "range=24h"));
            let points: Vec<serde_json::Value> =
                history.points(daily).iter().map(Point::to_json).collect();
            json(&serde_json::json!({
                "range": if daily { "24h" } else { "1h" },
                "step_s": if daily { 60 } else { 1 },
                "points": points,
            }))
        }
        "/v1/history/stream" => {
            // The receiver is the stream's state, carried from one message
            // to the next.

            sse(futures::stream::unfold(
                history.subscribe(),
                |mut live| async move {
                    let chunk = loop {
                        match tokio::time::timeout(Duration::from_secs(15), live.recv()).await {
                            Ok(Ok(point)) => {
                                break format!("event: point\ndata: {}\n\n", point.to_json());
                            }
                            Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {
                                continue;
                            }
                            Ok(Err(_)) => return None,
                            Err(_) => break ": keep-alive\n\n".to_owned(),
                        }
                    };

                    Some((chunk, live))
                },
            ))
        }
        _ => return None,
    })
}

fn page(rendered: Result<String, askama::Error>) -> Response<Body> {
    let body = match rendered {
        Ok(body) => body,
        Err(error) => {
            tracing::warn!(%error, "rendering the dashboard failed");
            return plain(StatusCode::INTERNAL_SERVER_ERROR, "rendering failed\n");
        }
    };

    let mut response = Response::new(whole(Bytes::from(body)));
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        "text/html; charset=utf-8".parse().expect("static"),
    );
    headers.insert(CACHE_CONTROL, "no-store".parse().expect("static"));

    // Section 10.7: a strict content security policy; the only scripts
    // and stylesheets are the embedded ones, the page's own styles are
    // inline, and the streams connect back to the same origin. A page of
    // the same origin may show the dashboard in a frame, as JupyterLab
    // does through jupyter-server-proxy; no other site may.

    headers.insert(
        CONTENT_SECURITY_POLICY,
        "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; connect-src 'self'; img-src 'self'; form-action 'none'; frame-ancestors 'self'"
            .parse()
            .expect("static"),
    );
    response
}

fn whole(bytes: Bytes) -> Body {
    Full::new(bytes).boxed_unsync()
}

/// Section 10.7: a development run's request page, `/request/ID`, and
/// the record as JSON at `/v1/requests/ID`. A panel's link to another
/// request's panel, `/_muru/toolbar/requests/ID/panels/NAME.html` as the toolbar
/// follows it, goes to that panel on the request's page (issue 706).
fn request_paths(path: &str, source: &Source, requests: &RequestSource) -> Option<Response<Body>> {
    if let Some((request_id, panel)) = path
        .strip_prefix("/_muru/toolbar/requests/")
        .and_then(|rest| rest.split_once("/panels/"))
        .and_then(|(id, panel)| Some((id, panel.strip_suffix(".html")?)))
    {
        let mut response = plain(StatusCode::SEE_OTHER, "see the request's page\n");

        if let Ok(location) = format!("../../../../../request/{request_id}#panel-{panel}").parse() {
            response
                .headers_mut()
                .insert(http::header::LOCATION, location);
        }

        return Some(response);
    }

    if let Some(request_id) = path.strip_prefix("/v1/requests/") {
        return Some(match requests(request_id) {
            Ok(view) => json(&view.json),
            Err(error) => {
                let mut response = json(&serde_json::json!({ "error": error }));
                *response.status_mut() = StatusCode::NOT_FOUND;
                response
            }
        });
    }

    let request_id = path.strip_prefix("/request/")?;
    let looked_up = requests(request_id);

    let (view, error) = match &looked_up {
        Ok(view) => (Some(view), ""),
        Err(error) => (None, error.as_str()),
    };

    let data = source();
    let mut response = page(
        RequestPage {
            app: &data.app,
            project: &data.project,
            started: &data.started,
            request_id,
            view,
            error,
        }
        .render(),
    );

    if view.is_none() {
        *response.status_mut() = StatusCode::NOT_FOUND;
    }

    Some(response)
}

fn plain(status: StatusCode, text: &'static str) -> Response<Body> {
    plain_text(status, text.to_owned())
}

fn plain_text(status: StatusCode, text: String) -> Response<Body> {
    let mut response = Response::new(whole(Bytes::from(text)));
    *response.status_mut() = status;
    response.headers_mut().insert(
        CONTENT_TYPE,
        "text/plain; charset=utf-8".parse().expect("static"),
    );
    response
}

/// Serve the daemon's dashboard and gateway on a bound listener until
/// the task is dropped. `history` holds the points the charts draw,
/// `events` gives the events as they happen, for the events stream, and
/// `debug` asks a release's workers what the inspection pages show.
#[allow(clippy::too_many_arguments)]
pub async fn serve_node(
    listener: TcpListener,
    source: NodeSource,
    metrics: NodeMetricsSource,
    history: Arc<History>,
    events: EventsSource,
    sessions: Arc<Sessions>,
    debug: DebugSource,
    processes: ProcessesSource,
) -> anyhow::Result<()> {
    let mut failures = muru_common::accept::Failures::new();

    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(error) => {
                accept_failed(error, &mut failures).await?;
                continue;
            }
        };

        let source = Arc::clone(&source);
        let metrics = Arc::clone(&metrics);
        let history = Arc::clone(&history);
        let events = Arc::clone(&events);
        let sessions = Arc::clone(&sessions);
        let debug = Arc::clone(&debug);
        let processes = Arc::clone(&processes);
        tokio::spawn(async move {
            let service = service_fn(move |request| {
                let source = Arc::clone(&source);
                let metrics = Arc::clone(&metrics);
                let history = Arc::clone(&history);
                let events = Arc::clone(&events);
                let sessions = Arc::clone(&sessions);
                let debug = Arc::clone(&debug);
                let processes = Arc::clone(&processes);
                async move {
                    Ok::<_, Infallible>(
                        respond_node(
                            &request, &source, &metrics, &history, &events, &sessions, &debug,
                            &processes,
                        )
                        .await,
                    )
                }
            });

            if let Err(error) = http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .await
            {
                tracing::debug!(%error, "dashboard connection ended with an error");
            }
        });
    }
}

#[allow(clippy::too_many_arguments)]
async fn respond_node(
    request: &Request<Incoming>,
    source: &NodeSource,
    metrics: &NodeMetricsSource,
    history: &Arc<History>,
    events: &EventsSource,
    sessions: &Sessions,
    debug: &DebugSource,
    processes: &ProcessesSource,
) -> Response<Body> {
    // Section 10.7: the dashboard shows and never changes, so it serves
    // GET alone, signing in included.

    if request.method() != Method::GET && request.method() != Method::HEAD {
        return plain(StatusCode::METHOD_NOT_ALLOWED, "only GET is served\n");
    }

    let path = request.uri().path();

    if path == "/login" {
        return login(request, sessions);
    }

    // The metrics are for Prometheus, which cannot sign in, and the
    // assets hold nothing of the node's; everything else needs a session.

    if path == "/metrics" {
        return match metrics().await {
            Some(text) => metrics_response(text),
            None => plain(StatusCode::SERVICE_UNAVAILABLE, "the daemon is stopping\n"),
        };
    }

    if let Some(response) = asset_path(path) {
        return response;
    }

    if !signed_in(request, sessions) {
        return sign_in_first(path);
    }

    if let Some(response) = history_paths(request, history) {
        return response;
    }

    if path == "/v1/events/stream" {
        // Each event as a rendered row for the page's table, and as JSON
        // in the same message's `json` field for scripts.

        return sse(futures::stream::unfold(events(), |mut live| async move {
            let chunk = loop {
                match tokio::time::timeout(Duration::from_secs(15), live.recv()).await {
                    Ok(Ok(event)) => {
                        let row = NodeEventRow { event: &event }
                            .render()
                            .unwrap_or_default()
                            .replace('\n', "");
                        break format!(
                            "event: event\ndata: {row}\n\nevent: json\ndata: {}\n\n",
                            serde_json::to_string(&event).unwrap_or_default()
                        );
                    }
                    Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
                    Ok(Err(_)) => return None,
                    Err(_) => break ": keep-alive\n\n".to_owned(),
                }
            };

            Some((chunk, live))
        }));
    }

    if let Some(response) = inspect_paths(request, debug, processes, "daemon").await {
        return response;
    }

    if let Some(response) = processes_paths(path, processes, true).await {
        return response;
    }

    let Some(data) = source().await else {
        return plain(StatusCode::SERVICE_UNAVAILABLE, "the daemon is stopping\n");
    };

    match path {
        "/" => page(NodePage { data: &data }.render()),
        "/fragment/node/overview" => page(NodeOverviewFragment { data: &data }.render()),
        "/fragment/node/requests" => page(NodeRequestsFragment { data: &data }.render()),
        "/fragment/node/events" => page(NodeEventsFragment { data: &data }.render()),
        "/fragment/node/logs" => page(NodeLogsFragment { data: &data }.render()),
        "/v1/status" => json(&serde_json::json!({
            "version": data.version,
            "pid": data.pid,
            "uptime": data.uptime,
            "listeners": data.listeners,
            "tunnels": data.tunnels,
            "edge_pid": data.edge_pid,
            "snapshot_version": data.snapshot_version,
            "metrics": data.metrics,
            "summary": data.summary,
        })),
        "/v1/apps" => json(&data.apps),
        "/v1/hosts" => json(&data.hosts),
        "/v1/routes" => json(&data.routes),
        "/v1/scaling" => json(&data.scaling),
        "/v1/rollouts" => json(&data.rollouts),
        "/v1/services" => json(&data.services),
        "/v1/events" => json(&data.events),
        "/v1/requests" => json(&data.requests),
        "/v1/websockets" => json(&data.websockets),
        _ => match path
            .strip_prefix("/v1/apps/")
            .and_then(|rest| rest.strip_suffix("/releases"))
        {
            Some(name) => match data.apps.iter().find(|app| app.name == name) {
                Some(app) => json(&app.releases),
                None => plain(StatusCode::NOT_FOUND, "no such application\n"),
            },
            None => plain(StatusCode::NOT_FOUND, "not found\n"),
        },
    }
}

/// Sections 10.7 and 11.7: the worker inspection pages, their fragments
/// and the same answers as JSON, each asking a release's workers the
/// operation it shows, as `muructl debug` does. A page or fragment
/// renders a refusal in its place; the JSON answers 409 with it.
async fn inspect_paths(
    request: &Request<Incoming>,
    debug: &DebugSource,
    processes: &ProcessesSource,
    home: &str,
) -> Option<Response<Body>> {
    use inspect::{failures, memory_views, merge_stacks, status_rows, tasks_views};

    let path = request.uri().path();

    let (kind, op) = if path == "/workers" || path == "/worker" {
        (path, "status")
    } else if let Some(op) = path.strip_prefix("/fragment/workers/") {
        ("fragment", op)
    } else {
        ("json", path.strip_prefix("/v1/debug/")?)
    };

    if !matches!(op, "status" | "stacks" | "tasks" | "memory") {
        return Some(plain(StatusCode::NOT_FOUND, "not found\n"));
    }

    // The release as app@release, and one worker for the worker page,
    // or when asked for.

    let query = signin::query_fields(request.uri().query().unwrap_or_default());
    let release = query.get("release").cloned().unwrap_or_default();

    let Some((app, id)) = release
        .split_once('@')
        .filter(|(app, id)| !app.is_empty() && !id.is_empty())
    else {
        return Some(plain(
            StatusCode::BAD_REQUEST,
            "release=APP@RELEASE names the release\n",
        ));
    };

    // A worker is named by its index within its group, with the group's
    // name and a slash in front outside the default group.

    let worker = match query.get("worker") {
        Some(text) => match muru_common::worker::WorkerName::parse(text) {
            Ok(name) => Some(name),
            Err(_) => {
                return Some(plain(
                    StatusCode::BAD_REQUEST,
                    "worker=N or worker=GROUP/N names a worker\n",
                ));
            }
        },
        None if kind == "/worker" => {
            return Some(plain(
                StatusCode::BAD_REQUEST,
                "worker=N or worker=GROUP/N names a worker\n",
            ));
        }
        None => None,
    };

    let asked = debug(DebugAsk {
        app: app.to_owned(),
        release: id.to_owned(),
        op: op.to_owned(),
        worker: worker.clone(),
    })
    .await;

    if kind == "json" {
        return Some(match asked {
            Ok(answer) => json(&answer),
            Err(error) => plain_text(StatusCode::CONFLICT, format!("{error}\n")),
        });
    }

    let (answer, error) = match asked {
        Ok(answer) => (answer, String::new()),
        Err(error) => (DebugAnswer::default(), error),
    };

    // Issue 1297: the status has each worker's contention over the last
    // minute and what holds the release's groups back, both from the
    // process view; without it the cells are empty.

    let mut status = Vec::new();
    let mut diagnoses = Vec::new();

    if op == "status" {
        status = status_rows(&answer);

        if let Ok(processes) = processes().await {
            inspect::with_contention(&mut status, &processes);
            diagnoses = inspect::diagnoses(&processes, app, id);
        }
    }

    Some(match (kind, op) {
        ("/workers", _) => page(
            WorkersPage {
                release: &release,
                home,
                status: &status,
                diagnoses: &diagnoses,
                error: &error,
            }
            .render(),
        ),
        ("/worker", _) => page(
            WorkerPage {
                release: &release,
                home,
                worker: &worker.map(|worker| worker.to_string()).unwrap_or_default(),
                status: &status,
                diagnoses: &diagnoses,
                error: &error,
            }
            .render(),
        ),
        (_, "status") => page(
            WorkersStatusFragment {
                release: &release,
                status: &status,
                diagnoses: &diagnoses,
                error: &error,
            }
            .render(),
        ),
        (_, "stacks") => page(
            WorkersStacksFragment {
                stacks: &merge_stacks(&answer),
                failures: &failures(&answer),
                error: &error,
            }
            .render(),
        ),
        (_, "tasks") => page(
            WorkersTasksFragment {
                tasks: &tasks_views(&answer),
                error: &error,
            }
            .render(),
        ),
        _ => page(
            WorkersMemoryFragment {
                memory: &memory_views(&answer),
                error: &error,
            }
            .render(),
        ),
    })
}

/// Sections 10.7 and 13.10: the Processes section's fragment, refreshed
/// every two seconds, and the same answer as JSON at `/v1/processes`,
/// both from the admin operation `muructl status --processes` reads. The
/// user column is shown `with_user`, under the daemon.
async fn processes_paths(
    path: &str,
    processes: &ProcessesSource,
    with_user: bool,
) -> Option<Response<Body>> {
    if path != "/v1/processes" && path != "/fragment/processes" {
        return None;
    }

    let answer = processes().await;

    if path == "/v1/processes" {
        return Some(match answer {
            Ok(answer) => json(&answer),
            Err(error) => plain_text(StatusCode::SERVICE_UNAVAILABLE, format!("{error}\n")),
        });
    }

    let now = std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64);

    let (rows, state_dir, error) = match answer {
        Ok(answer) => {
            let state_dir = answer
                .get("state_dir")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned();
            (processes::rows(&answer, now), state_dir, String::new())
        }
        Err(error) => (Vec::new(), String::new(), error),
    };

    Some(page(
        processes::ProcessesFragment {
            rows: &rows,
            with_user,
            state_dir: &state_dir,
            error: &error,
            marked: rows.iter().any(|row| row.rate.ends_with('*')),
        }
        .render(),
    ))
}

/// Whether a request names a live session, by a bearer token or its
/// cookie.
fn signed_in(request: &Request<Incoming>, sessions: &Sessions) -> bool {
    let bearer = request
        .headers()
        .get(http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));

    if let Some(token) = bearer {
        return sessions.live(token.trim());
    }

    request
        .headers()
        .get_all(http::header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .any(|(name, id)| name == signin::SESSION_COOKIE && sessions.live(id.trim()))
}

/// What a request without a session gets: a page saying how to sign in
/// for the dashboard itself, and a plain refusal for the rest.
fn sign_in_first(path: &str) -> Response<Body> {
    if path != "/" {
        return plain(
            StatusCode::UNAUTHORIZED,
            "not signed in; muructl dashboard login gives a link, or with --token a token for scripts\n",
        );
    }

    let mut response = page(Ok(SIGN_IN_PAGE.to_owned()));
    *response.status_mut() = StatusCode::UNAUTHORIZED;
    response
}

/// The page a browser without a session is shown.
const SIGN_IN_PAGE: &str = "<!doctype html>
<html lang=\"en\">
<head>
<meta charset=\"utf-8\">
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">
<title>Muru: sign in</title>
<style>
:root { color-scheme: light dark; }
body { margin: 0; font: 15px/1.45 system-ui, sans-serif; }
main { max-width: 36rem; margin: 4rem auto; padding: 0 1.5rem; }
code { font-size: 0.95em; }
</style>
</head>
<body>
<main>
<h1>Sign in to the Muru dashboard</h1>
<p>Run <code>muructl dashboard login</code> where the daemon runs, and open the link it prints within five minutes.</p>
</main>
</body>
</html>
";

/// The page a login link goes to once signed in: `next`, when it is a
/// relative path under the dashboard (letters, digits, `-`, `_`, `.` and
/// `/`, not starting with `/` and with no `..`), else the front page.
pub fn after_login(next: Option<&str>) -> String {
    let decoded = next.map(|next| next.replace("%2F", "/").replace("%2f", "/"));

    match decoded {
        Some(next)
            if !next.is_empty()
                && !next.starts_with('/')
                && !next.contains("..")
                && next
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_./".contains(&byte)) =>
        {
            format!("./{next}")
        }
        _ => "./".to_owned(),
    }
}

/// Redeem a login link: a session cookie and on to the page it names, or
/// back to the front page.
fn login(request: &Request<Incoming>, sessions: &Sessions) -> Response<Body> {
    let query = request.uri().query().unwrap_or_default();
    let field = |name: &str| {
        query
            .split('&')
            .find_map(|pair| pair.strip_prefix(name)?.strip_prefix('='))
    };
    let code = field("code").unwrap_or_default();
    let next = after_login(field("next"));

    let Some(id) = sessions.redeem(code) else {
        return plain(
            StatusCode::FORBIDDEN,
            "this login link is unknown, used or expired; muructl dashboard login gives another\n",
        );
    };

    // The page is wherever the link was opened from, so the dashboard
    // works under a proxy's path prefix, and the cookie, with no Path,
    // is kept for that prefix alone.

    let mut response = plain(StatusCode::SEE_OTHER, "signed in\n");
    let headers = response.headers_mut();
    headers.insert(
        http::header::LOCATION,
        next.parse()
            .unwrap_or_else(|_| "./".parse().expect("static")),
    );

    if let Ok(cookie) = format!(
        "{}={id}; Max-Age=43200; HttpOnly; SameSite=Strict",
        signin::SESSION_COOKIE
    )
    .parse()
    {
        headers.insert(http::header::SET_COOKIE, cookie);
    }

    response
}

/// A Server-Sent Events response from a stream of messages.
fn sse<S>(messages: S) -> Response<Body>
where
    S: futures::Stream<Item = String> + Send + 'static,
{
    use futures::StreamExt as _;

    let frames = messages.map(|message| Ok::<_, Infallible>(Frame::data(Bytes::from(message))));
    let mut response = Response::new(BodyExt::boxed_unsync(StreamBody::new(frames)));
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, "text/event-stream".parse().expect("static"));
    headers.insert(CACHE_CONTROL, "no-store".parse().expect("static"));
    headers.insert(
        http::header::HeaderName::from_static("x-accel-buffering"),
        "no".parse().expect("static"),
    );
    response
}

fn json<T: serde::Serialize>(value: &T) -> Response<Body> {
    let body = match serde_json::to_vec(value) {
        Ok(body) => body,
        Err(error) => {
            tracing::warn!(%error, "encoding the gateway response failed");
            return plain(StatusCode::INTERNAL_SERVER_ERROR, "encoding failed\n");
        }
    };

    let mut response = Response::new(whole(Bytes::from(body)));
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, "application/json".parse().expect("static"));
    headers.insert(CACHE_CONTROL, "no-store".parse().expect("static"));
    response
}

fn asset(bytes: &'static [u8], content_type: &'static str) -> Response<Body> {
    let mut response = Response::new(whole(Bytes::from_static(bytes)));
    response
        .headers_mut()
        .insert(CONTENT_TYPE, content_type.parse().expect("static"));
    response.headers_mut().insert(
        CACHE_CONTROL,
        "public, max-age=86400".parse().expect("static"),
    );
    response
}

fn metrics_response(text: String) -> Response<Body> {
    let mut response = Response::new(whole(Bytes::from(text)));
    response
        .headers_mut()
        .insert(CONTENT_TYPE, METRICS_CONTENT_TYPE.parse().expect("static"));
    response
        .headers_mut()
        .insert(CACHE_CONTROL, "no-store".parse().expect("static"));
    response
}

#[cfg(test)]
mod tests {
    use askama::Template;

    // Issue 1297: a recent request's row draws its phases as a bar, and
    // is marked when it was mostly queued or mostly delayed, which the
    // filters show alone.

    #[test]
    fn a_recent_request_is_drawn_as_a_bar_of_its_phases() {
        let micros = |micros: u64| Some(std::time::Duration::from_micros(micros));
        let row = |id: &str, queue: u64, handler: u64| super::RequestRow {
            request_id: id.to_owned(),
            bar: super::phasebar::bar(&super::phasebar::Times {
                total: std::time::Duration::from_micros(queue + handler + 500),
                queue: std::time::Duration::from_micros(queue),
                phases: [
                    micros(500),
                    None,
                    None,
                    None,
                    None,
                    None,
                    micros(handler),
                    None,
                    None,
                ],
                ..super::phasebar::Times::default()
            }),
            ..super::RequestRow::default()
        };
        let data = super::Data {
            requests: vec![row("quick", 500, 9000), row("queued", 9000, 500)],
            ..super::Data::default()
        };
        let page = super::RequestsFragment { data: &data }.render().unwrap();

        assert!(page.contains("<th title=\"Where the request's time went"));
        assert!(!page.contains(">Queue<"));
        assert!(page.contains(r#"<i class="ph-edge" style="width:5.0%"></i><i class="ph-queue" style="width:5.0%"></i><i class="ph-handler" style="width:90.0%"></i>"#));
        assert!(page.contains(r#"title="edge 0.50 ms, queue 0.50 ms, handler 9.00 ms""#));

        // The filter hides the rows that are not marked.

        let rows: Vec<&str> = page.matches("<tr class=\"request").collect();
        assert_eq!(rows.len(), 2);
        assert_eq!(page.matches(r#"<tr class="request queued">"#).count(), 1);
        let waited = page.find(r#"<tr class="request queued">"#).unwrap();
        assert!(page[waited..].contains("queued"));
        assert!(!page[waited..].contains("quick"));

        let node = super::NodeData {
            requests: vec![super::NodeRequestRow {
                bar: data.requests[1].bar.clone(),
                ..super::NodeRequestRow::default()
            }],
            ..super::NodeData::default()
        };
        let page = super::NodeRequestsFragment { data: &node }
            .render()
            .unwrap();
        assert!(page.contains(r#"<tr class="request queued">"#));
        assert!(page.contains(r#"<i class="ph-queue" style="width:90.0%"></i>"#));
    }

    // A request that came through a run's tunnel is marked in the list,
    // with its visitor's address (section 13.17).

    #[test]
    fn a_request_through_the_tunnel_is_marked() {
        let row = |tunnel: Option<&str>| super::RequestRow {
            tunnel: tunnel.map(str::to_owned),
            ..super::RequestRow::default()
        };
        let data = super::Data {
            requests: vec![row(None), row(Some("203.0.113.7"))],
            ..super::Data::default()
        };
        let page = super::RequestsFragment { data: &data }.render().unwrap();

        assert_eq!(page.matches(r#"class="via""#).count(), 1);
        assert!(page.contains(r#"title="Through the tunnel, from 203.0.113.7">tunnel</span>"#));
    }

    #[test]
    fn the_workers_table_has_each_workers_contention_and_the_diagnosis() {
        let mut status = vec![
            super::inspect::StatusRow {
                worker: "0".to_owned(),
                pid: 100,
                ..super::inspect::StatusRow::default()
            },
            super::inspect::StatusRow {
                worker: "1".to_owned(),
                pid: 101,
                ..super::inspect::StatusRow::default()
            },
        ];
        let processes = serde_json::json!({
            "root": {"pid": 1, "children": [{"pid": 50, "children": [
                {"pid": 100, "figures": {"contention": {
                    "gil_wait_share": 0.25, "gc_share": 0.004, "cpu_share": 0.5,
                }}},
                {"pid": 101, "figures": {"contention": {
                    "loop_lag_p95_ms": 120.0, "loop_waiting": 2, "loop_waiting_max": 14,
                    "gc_share": 0.0, "cpu_share": 0.97,
                }}},
            ]}]},
            "diagnoses": [
                {"app": "shop", "release": "r1", "group": "default", "bottleneck": "gil",
                 "diagnosis": "contended on the GIL", "advice": "more processes"},
                {"app": "shop", "release": "r1", "group": "api", "bottleneck": "throttled",
                 "diagnosis": "throttled by the CPU quota", "advice": ""},
                {"app": "other", "release": "r1", "group": "default", "bottleneck": "cpu",
                 "diagnosis": "not this release's", "advice": ""},
            ],
        });

        super::inspect::with_contention(&mut status, &processes);
        let diagnoses = super::inspect::diagnoses(&processes, "shop", "r1");
        assert_eq!(
            diagnoses,
            [
                "contended on the GIL; try more processes",
                "api: throttled by the CPU quota"
            ]
        );

        let page = super::WorkersStatusFragment {
            release: "shop@r1",
            status: &status,
            diagnoses: &diagnoses,
            error: "",
        }
        .render()
        .unwrap();

        assert!(page.contains(
            r#"<p class="diagnosis level-warning">contended on the GIL; try more processes</p>"#
        ));

        for column in [
            ">GIL wait<",
            ">Loop lag<",
            ">Loop waiting<",
            ">GC<",
            ">CPU<",
        ] {
            assert!(page.contains(column), "{column}");
        }

        // The first has a GIL and no loop, the second a loop and no
        // GIL: the cells of what a worker has not are empty, and those
        // at their threshold are marked.

        assert!(page.contains(r#"<td class="num over">25%</td><td class="num"></td><td class="num"></td><td class="num">0.4%</td><td class="num">50%</td>"#));
        assert!(page.contains(r#"<td class="num"></td><td class="num over">120.0 ms</td><td class="num over">2 / 14</td><td class="num">0%</td><td class="num over">97%</td>"#));
    }

    #[test]
    fn a_login_link_goes_on_to_a_relative_page_alone() {
        assert_eq!(
            super::after_login(Some("request%2Fabc-123")),
            "./request/abc-123"
        );
        assert_eq!(super::after_login(Some("request/abc")), "./request/abc");
        assert_eq!(super::after_login(Some("/elsewhere")), "./");
        assert_eq!(super::after_login(Some("../up")), "./");
        assert_eq!(super::after_login(Some("http:%2F%2Fevil")), "./");
        assert_eq!(super::after_login(None), "./");
    }

    use super::*;

    #[test]
    fn a_panel_link_goes_to_the_panel_on_the_requests_page() {
        let source: Source = Arc::new(|| unreachable!("a panel link reads no data"));
        let requests: RequestSource = Arc::new(|_| Err("not kept".to_owned()));

        // Five steps up from .../_muru/toolbar/requests/A1/panels/ is the
        // dashboard's own root, whatever prefix it is served under.

        let response = request_paths(
            "/_muru/toolbar/requests/A1/panels/errors.html",
            &source,
            &requests,
        )
        .expect("a panel link is answered");
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            response.headers()[http::header::LOCATION],
            "../../../../../request/A1#panel-errors"
        );

        assert!(
            request_paths("/_muru/requests/A1/panels/errors.html", &source, &requests).is_none()
        );
    }

    #[test]
    fn a_side_is_shown_as_busy_of_slots_and_a_missing_one_as_a_dash() {
        assert_eq!(side_cell(&SlotSide::of(3, 4)), "3/4");
        assert_eq!(side_cell(&SlotSide::of(0, 1000)), "0/1000");
        assert_eq!(SlotSide::of(0, 0), None);
        assert_eq!(side_cell(&None), "-");
    }

    #[test]
    fn a_releases_commit_links_to_its_url_with_its_description_beside_it() {
        let data = NodeData {
            apps: vec![AppRow {
                name: "shop".to_owned(),
                releases: vec![ReleaseRow {
                    id: "r7".to_owned(),
                    commit: "4f2a9c1e0b3d+".to_owned(),
                    git_ref: "main".to_owned(),
                    url: "https://git.example.com/shop/pull/42".to_owned(),
                    description: "Fix <the> total".to_owned(),
                    ..ReleaseRow::default()
                }],
                ..AppRow::default()
            }],
            ..NodeData::default()
        };
        let page = NodeOverviewFragment { data: &data }.render().unwrap();

        // Issue 866: the description is escaped, as every value is.

        assert!(
            page.contains(
                r#"<a href="https://git.example.com/shop/pull/42"><code>4f2a9c1e0b3d+</code></a> main"#
            ),
            "{page}"
        );
        assert!(
            page.contains("Fix &#60;the&#62; total") || page.contains("Fix &lt;the&gt; total"),
            "{page}"
        );
    }

    #[test]
    fn a_table_has_the_columns_of_the_sides_its_rows_have() {
        let release = |threads, event_loop| ReleaseRow {
            threads,
            event_loop,
            ..ReleaseRow::default()
        };
        let node = |releases| NodeData {
            apps: vec![AppRow {
                releases,
                ..AppRow::default()
            }],
            ..NodeData::default()
        };

        let wsgi = node(vec![release(SlotSide::of(1, 4), None)]);
        assert!(wsgi.has_threads() && !wsgi.has_event_loop());

        let mixed = node(vec![
            release(SlotSide::of(1, 4), None),
            release(None, SlotSide::of(12, 1000)),
        ]);
        assert!(mixed.has_threads() && mixed.has_event_loop());
    }
}
