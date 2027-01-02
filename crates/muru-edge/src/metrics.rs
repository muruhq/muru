//! Prometheus metrics (design specification section 11.1): counters and
//! histograms of the requests the edge completed, gauges from its worker
//! pools, and the text exposition format. The edge reports its samples to
//! the daemon, which adds its own and serves them on `/metrics`; a
//! development run serves them from its dashboard.

use std::borrow::Borrow;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use muru_proto::edge::v1 as pb;

use crate::access::{AccessLog, ClientTimes, Phases, Record, Waits};
use crate::routing::Routing;

/// One sample: a metric name, its labels in order, and its value.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    /// The metric name, with `_bucket`, `_sum` or `_count` for a
    /// histogram's samples.
    pub name: String,
    /// Label names and values, in the order they are written.
    pub labels: Vec<(String, String)>,
    /// The value.
    pub value: f64,
}

/// The group a detour's requests are counted under (section 9.13).
pub const DETOUR_GROUP: &str = "detour";

impl Sample {
    /// Whether the sample counts a detour's requests, which conditions,
    /// rollout gates and the autoscaler leave out (section 9.13); the
    /// access log, `muructl metrics` and the dashboard keep them.
    pub fn of_a_detour(&self) -> bool {
        self.labels
            .iter()
            .any(|(label, value)| label == "group" && value == DETOUR_GROUP)
    }

    /// A sample with string labels.
    pub fn new(name: &str, labels: &[(&str, &str)], value: f64) -> Self {
        Self {
            name: name.to_owned(),
            labels: labels
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
            value,
        }
    }

    /// The sample as the control protocol carries it.
    pub fn to_message(&self) -> pb::Sample {
        pb::Sample {
            name: self.name.clone(),
            labels: self
                .labels
                .iter()
                .map(|(name, value)| pb::Label {
                    name: name.clone(),
                    value: value.clone(),
                })
                .collect(),
            value: self.value,
        }
    }

    /// A sample from the control protocol.
    pub fn from_message(message: pb::Sample) -> Self {
        Self {
            name: message.name,
            labels: message
                .labels
                .into_iter()
                .map(|label| (label.name, label.value))
                .collect(),
            value: message.value,
        }
    }
}

/// What kind of metric a family is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Only ever goes up.
    Counter,
    /// A measurement of now.
    Gauge,
    /// Cumulative buckets with a sum and a count.
    Histogram,
}

/// One of the three ways Muru serves, each of which gives `/metrics`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// The daemon, with an edge process of its own.
    Daemon,
    /// `muructl serve`, in a container.
    Serve,
    /// `muructl run`, in development.
    Run,
}

/// The modes that export a family (issue 1325). This is the one place
/// that says so: a run and a serve write no family their mode is not
/// among, and the metrics guide's table is checked against it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Modes {
    /// The daemon, `muructl serve` and `muructl run`.
    All,
    /// The daemon and `muructl serve`, which a development run has no
    /// source for.
    DaemonAndServe,
    /// The daemon alone.
    Daemon,
    /// `muructl run` alone, which is where a quick tunnel is.
    Run,
}

impl Modes {
    /// Whether `mode` exports a family of these modes.
    pub fn has(self, mode: Mode) -> bool {
        match self {
            Self::All => true,
            Self::DaemonAndServe => mode != Mode::Run,
            Self::Daemon => mode == Mode::Daemon,
            Self::Run => mode == Mode::Run,
        }
    }

    /// What the metrics guide says at the end of a family's row, which
    /// is nothing for a family every mode exports.
    pub fn note(self) -> &'static str {
        match self {
            Self::All => "",
            Self::DaemonAndServe => "; under the daemon and `muructl serve`",
            Self::Daemon => "; under the daemon",
            Self::Run => "; under `muructl run --tunnel`",
        }
    }
}

/// A metric family: its name, kind and HELP text, and the modes that
/// export it.
#[derive(Debug, Clone, Copy)]
pub struct Family {
    /// The name every sample of the family starts with.
    pub name: &'static str,
    /// Its kind, for the TYPE line.
    pub kind: Kind,
    /// Its HELP line.
    pub help: &'static str,
    /// The modes that export it.
    pub modes: Modes,
}

/// Every family, in the order the exposition lists them.
pub const FAMILIES: &[Family] = &[
    Family {
        name: "muru_requests_total",
        kind: Kind::Counter,
        help: "Requests completed, by status class, the reason when the edge generated the response, and the client class.",
        modes: Modes::All,
    },
    Family {
        name: "muru_request_duration_seconds",
        kind: Kind::Histogram,
        help: "Time a request spent waiting for a worker (queue), in the application, in all for a request a worker or an upstream took (served), and in all for every request (total).",
        modes: Modes::All,
    },
    Family {
        name: "muru_request_phase_seconds",
        kind: Kind::Histogram,
        help: "Where a request's time went, phase by phase from the edge to the application and back, its wait for a worker (queue) included, with buckets from 1 microsecond.",
        modes: Modes::All,
    },
    Family {
        name: "muru_request_gil_wait_seconds",
        kind: Kind::Histogram,
        help: "How long each request waited for the GIL as its worker first handed it to Python. A sign of contention, not the time lost to it. Buckets from 1 microsecond.",
        modes: Modes::All,
    },
    Family {
        name: "muru_request_gc_pause_seconds",
        kind: Kind::Histogram,
        help: "The time of the garbage collections that ran in the worker while each request was in flight, with buckets from 1 microsecond.",
        modes: Modes::All,
    },
    Family {
        name: "muru_request_loop_held_seconds",
        kind: Kind::Histogram,
        help: "How long each ASGI request waited for its worker's event loop to run its task, at its start and at each wake, with buckets from 1 microsecond.",
        modes: Modes::All,
    },
    Family {
        name: "muru_request_cpu_seconds",
        kind: Kind::Histogram,
        help: "The CPU time, user and system, each finished request used on its application thread until the end of its response, with buckets from 1 microsecond.",
        modes: Modes::All,
    },
    Family {
        name: "muru_request_wait_seconds",
        kind: Kind::Histogram,
        help: "How long each request a worker served waited in all: for a worker (queue), for a thread, for the GIL and for the event loop, with buckets from 1 microsecond.",
        modes: Modes::All,
    },
    Family {
        name: "muru_request_read_seconds",
        kind: Kind::Histogram,
        help: "How long requests took to arrive: from the first byte on the connection to the head being parsed, and an upload being received.",
        modes: Modes::All,
    },
    Family {
        name: "muru_response_send_blocked_seconds",
        kind: Kind::Histogram,
        help: "How long, over a response, the edge held the next piece of its body before the client took it.",
        modes: Modes::All,
    },
    Family {
        name: "muru_request_bytes_total",
        kind: Kind::Counter,
        help: "Body bytes received from clients, by application, release and listener; a WebSocket's count when it closes.",
        modes: Modes::All,
    },
    Family {
        name: "muru_response_bytes_total",
        kind: Kind::Counter,
        help: "Body bytes sent to clients, by application, release and listener; a WebSocket's count when it closes.",
        modes: Modes::All,
    },
    Family {
        name: "muru_link_connects_total",
        kind: Kind::Counter,
        help: "Connections the edge opened to workers, by group and outcome: ok, refused, timeout or error.",
        modes: Modes::All,
    },
    Family {
        name: "muru_link_connect_seconds",
        kind: Kind::Histogram,
        help: "How long opening a connection to a worker took, to its HELLO, for those that connected.",
        modes: Modes::All,
    },
    Family {
        name: "muru_request_retries_total",
        kind: Kind::Counter,
        help: "Requests sent again to another worker after the first closed its connection before reading them.",
        modes: Modes::All,
    },
    Family {
        name: "muru_access_log_dropped_total",
        kind: Kind::Counter,
        help: "Access log lines dropped because the writer had fallen behind; the requests are still counted.",
        modes: Modes::All,
    },
    Family {
        name: "muru_app_output_dropped_total",
        kind: Kind::Counter,
        help: "Lines of an application's output dropped because its log did not keep up or could not be written.",
        modes: Modes::All,
    },
    Family {
        name: "muru_requests_in_flight",
        kind: Kind::Gauge,
        help: "Requests the edge has taken and not yet answered; a WebSocket counts until its handshake is answered.",
        modes: Modes::All,
    },
    Family {
        name: "muru_websocket_connections",
        kind: Kind::Gauge,
        help: "WebSockets open, by application, release, group and mount.",
        modes: Modes::All,
    },
    Family {
        name: "muru_websockets_closed_total",
        kind: Kind::Counter,
        help: "WebSockets closed, by application, release, group and mount, which side closed, and how.",
        modes: Modes::All,
    },
    Family {
        name: "muru_websocket_duration_seconds",
        kind: Kind::Histogram,
        help: "How long WebSockets stayed open, by application, release and group.",
        modes: Modes::All,
    },
    Family {
        name: "muru_upload_spool_bytes",
        kind: Kind::Gauge,
        help: "Bytes of uploads the edge holds for requests in progress, by application.",
        modes: Modes::All,
    },
    Family {
        name: "muru_rate_limited_total",
        kind: Kind::Counter,
        help: "Requests a rate limit refused, delayed or only logged, by limit, client class and action.",
        modes: Modes::All,
    },
    Family {
        name: "muru_handoffs_total",
        kind: Kind::Counter,
        help: "Requests handed between WSGI and ASGI in the worker, by application, release, group and the interface handed to.",
        modes: Modes::All,
    },
    Family {
        name: "muru_auth_requests_total",
        kind: Kind::Counter,
        help: "Authentication sub-requests, by result: allowed, cached, denied or unavailable.",
        modes: Modes::All,
    },
    Family {
        name: "muru_queue_depth",
        kind: Kind::Gauge,
        help: "Requests waiting for a worker slot.",
        modes: Modes::All,
    },
    Family {
        name: "muru_queue_waiting_seconds_total",
        kind: Kind::Counter,
        help: "Time requests have spent waiting for a worker slot, added up over the requests as it passes, by the side they wait for: threads, or the event loop.",
        modes: Modes::All,
    },
    Family {
        name: "muru_queue_refused_total",
        kind: Kind::Counter,
        help: "Requests refused a wait for a worker slot, by the limit that was reached: wait when the workers were too far behind to reach the request in time, else how many may wait in the worker group, the application or the edge.",
        modes: Modes::All,
    },
    Family {
        name: "muru_queue_behind",
        kind: Kind::Gauge,
        help: "1 while a group's workers are so far behind that a request may wait for less than its queue timeout, else 0.",
        modes: Modes::All,
    },
    Family {
        name: "muru_queue_limit",
        kind: Kind::Gauge,
        help: "How many requests may wait for a worker slot, by limit: group, app or edge. A limit that is not set has no series.",
        modes: Modes::All,
    },
    Family {
        name: "muru_request_oldest_seconds",
        kind: Kind::Gauge,
        help: "The age of the oldest request in flight, by state: queued for a worker slot, or running. An open WebSocket is not among them. 0 when there is none.",
        modes: Modes::All,
    },
    Family {
        name: "muru_slots_busy",
        kind: Kind::Gauge,
        help: "Worker slots holding a request, by side: threads, or the event loop.",
        modes: Modes::All,
    },
    Family {
        name: "muru_slots_held_open",
        kind: Kind::Gauge,
        help: "Busy slots of the event loop held by a connection that stays open: a WebSocket or an event stream.",
        modes: Modes::All,
    },
    Family {
        name: "muru_slots_total",
        kind: Kind::Gauge,
        help: "Worker slots across the workers, by side: threads, or the event loop's concurrency.",
        modes: Modes::All,
    },
    Family {
        name: "muru_edge_loop_lag_seconds",
        kind: Kind::Histogram,
        help: "How much later than due the edge's heartbeat, a task on its runtime that wakes every 100 ms, woke.",
        modes: Modes::All,
    },
    Family {
        name: "muru_edge_cpu_seconds_total",
        kind: Kind::Counter,
        help: "The CPU time, user and system, of the process the edge runs in.",
        modes: Modes::All,
    },
    Family {
        name: "muru_capacity_utilization",
        kind: Kind::Gauge,
        help: "The share of a group in use: its busy slots over its slots, of the busier side, or the share of a core each worker with an event loop uses, whichever is larger, averaged over the last 30 seconds.",
        modes: Modes::All,
    },
    Family {
        name: "muru_upstream_health",
        kind: Kind::Gauge,
        help: "Whether an upstream address takes requests: 1 in service, 0 unhealthy or ejected.",
        modes: Modes::All,
    },
    Family {
        name: "muru_workers_ready",
        kind: Kind::Gauge,
        help: "Workers listening for requests.",
        modes: Modes::All,
    },
    Family {
        name: "muru_workers_desired",
        kind: Kind::Gauge,
        help: "Workers the autoscaler is bringing each group to, by application, release and group.",
        modes: Modes::DaemonAndServe,
    },
    Family {
        name: "muru_scaling_decisions_total",
        kind: Kind::Counter,
        help: "Autoscaler decisions, by application, release, group and direction.",
        modes: Modes::DaemonAndServe,
    },
    Family {
        name: "muru_churn_reaps_total",
        kind: Kind::Counter,
        help: "Workers the autoscaler reaped in the last hour, by application, release and group.",
        modes: Modes::DaemonAndServe,
    },
    Family {
        name: "muru_worker_requests_total",
        kind: Kind::Counter,
        help: "Requests a worker has served since it started, as it last reported.",
        modes: Modes::All,
    },
    Family {
        name: "muru_worker_modules_loaded_total",
        kind: Kind::Counter,
        help: "Modules a worker has loaded for the first time since the fork, as it last reported.",
        modes: Modes::All,
    },
    Family {
        name: "muru_worker_module_load_seconds_total",
        kind: Kind::Counter,
        help: "Time a worker has spent loading modules for the first time since the fork, the outermost loads summed, as it last reported.",
        modes: Modes::All,
    },
    Family {
        name: "muru_worker_load_seconds",
        kind: Kind::Gauge,
        help: "How long a worker took to import the application itself, with per-worker imports.",
        modes: Modes::All,
    },
    Family {
        name: "muru_release_load_seconds",
        kind: Kind::Gauge,
        help: "How long a release's host took to import the application before the fork, by application and release.",
        modes: Modes::All,
    },
    Family {
        name: "muru_worker_sync_threads_busy",
        kind: Kind::Gauge,
        help: "Threads of a worker's pool for synchronous code running a call, as it last reported.",
        modes: Modes::All,
    },
    Family {
        name: "muru_worker_sync_threads",
        kind: Kind::Gauge,
        help: "Threads in a worker's pool for synchronous code.",
        modes: Modes::All,
    },
    Family {
        name: "muru_worker_requests_in_flight",
        kind: Kind::Gauge,
        help: "Requests a worker was serving when it last reported.",
        modes: Modes::All,
    },
    Family {
        name: "muru_worker_cpu_seconds_total",
        kind: Kind::Counter,
        help: "CPU time a worker has used, user and system, as it last reported.",
        modes: Modes::All,
    },
    Family {
        name: "muru_worker_threads_held_seconds_total",
        kind: Kind::Counter,
        help: "Time requests have held a worker's application threads, added up over the threads as it passes, as it last reported.",
        modes: Modes::All,
    },
    Family {
        name: "muru_worker_request_cpu_seconds_total",
        kind: Kind::Counter,
        help: "CPU time requests have used on a worker's application threads, user and system, as it last reported.",
        modes: Modes::All,
    },
    Family {
        name: "muru_worker_memory_bytes",
        kind: Kind::Gauge,
        help: "A worker's memory as it last reported it, by measure: rss, pss or uss.",
        modes: Modes::All,
    },
    Family {
        name: "muru_handoff_queue_wait_seconds",
        kind: Kind::Histogram,
        help: "How long requests handed from ASGI to WSGI waited for a thread.",
        modes: Modes::All,
    },
    Family {
        name: "muru_gil_wait_seconds",
        kind: Kind::Histogram,
        help: "How long a worker's threads waited for the GIL when they had work to run, as it last reported.",
        modes: Modes::All,
    },
    Family {
        name: "muru_loop_lag_seconds",
        kind: Kind::Histogram,
        help: "How much later than due a worker's event loop heartbeat ran, as it last reported.",
        modes: Modes::All,
    },
    Family {
        name: "muru_worker_loop_waiting",
        kind: Kind::Gauge,
        help: "Requests a worker has scheduled on its event loop whose tasks had not started, as it last reported.",
        modes: Modes::All,
    },
    Family {
        name: "muru_worker_loop_waiting_max",
        kind: Kind::Gauge,
        help: "The most requests a worker had waiting for its event loop between its last two reports.",
        modes: Modes::All,
    },
    Family {
        name: "muru_gc_collections_total",
        kind: Kind::Counter,
        help: "Garbage collections a worker has run, by generation, as it last reported.",
        modes: Modes::All,
    },
    Family {
        name: "muru_gc_seconds_total",
        kind: Kind::Counter,
        help: "Time a worker has spent in garbage collection, by generation.",
        modes: Modes::All,
    },
    Family {
        name: "muru_gc_collected_objects_total",
        kind: Kind::Counter,
        help: "Objects a worker's garbage collections freed, by generation.",
        modes: Modes::All,
    },
    Family {
        name: "muru_gc_pause_seconds",
        kind: Kind::Histogram,
        help: "How long a worker's garbage collections paused it, by generation and whether requests were in flight.",
        modes: Modes::All,
    },
    Family {
        name: "muru_worker_recycles_total",
        kind: Kind::Counter,
        help: "Workers their host replaced, by reason: max_requests, max_lifetime, memory, hard_timeout, loop_stalled or gil_stalled.",
        modes: Modes::All,
    },
    Family {
        name: "muru_worker_swaps_waiting",
        kind: Kind::Gauge,
        help: "Replacements of a group's workers waiting their turn under its max_surge and max_unavailable.",
        modes: Modes::All,
    },
    Family {
        name: "muru_worker_exits_total",
        kind: Kind::Counter,
        help: "Workers that exited, by reason: scaled_in, crashed or start_failed.",
        modes: Modes::All,
    },
    Family {
        name: "muru_server_exits_total",
        kind: Kind::Counter,
        help: "Instances of a managed HTTP server release that exited, by outcome: clean or failed.",
        modes: Modes::Daemon,
    },
    Family {
        name: "muru_server_memory_stops_total",
        kind: Kind::Counter,
        help: "Instances of a managed HTTP server release stopped for their memory, by reason: hard_limit, soft_limit or container_memory.",
        modes: Modes::Daemon,
    },
    Family {
        name: "muru_server_memory_bytes",
        kind: Kind::Gauge,
        help: "What the process group of a managed HTTP server's instance holds, by measure: pss on Linux, rss elsewhere.",
        modes: Modes::Daemon,
    },
    Family {
        name: "muru_service_instances",
        kind: Kind::Gauge,
        help: "Instances of a service in each state: stopped, starting, running, backoff, stopping, exited or failed.",
        modes: Modes::All,
    },
    Family {
        name: "muru_service_up",
        kind: Kind::Gauge,
        help: "Whether every instance of a service is running: 1 or 0.",
        modes: Modes::All,
    },
    Family {
        name: "muru_service_restarts_total",
        kind: Kind::Counter,
        help: "Starts of a service's instances that followed an exit the program made.",
        modes: Modes::All,
    },
    Family {
        name: "muru_service_exits_total",
        kind: Kind::Counter,
        help: "Exits a service's instances made themselves, by outcome: clean or failed.",
        modes: Modes::All,
    },
    Family {
        name: "muru_service_memory_stops_total",
        kind: Kind::Counter,
        help: "Instances of a service stopped for their memory, by reason: hard_limit, soft_limit or container_memory.",
        modes: Modes::All,
    },
    Family {
        name: "muru_service_memory_bytes",
        kind: Kind::Gauge,
        help: "What the process group of a service's instance holds, by measure: pss on Linux, rss elsewhere.",
        modes: Modes::All,
    },
    Family {
        name: "muru_service_start_time_seconds",
        kind: Kind::Gauge,
        help: "When the process of a service's instance was started, in seconds since the epoch.",
        modes: Modes::All,
    },
    Family {
        name: "muru_connections_open",
        kind: Kind::Gauge,
        help: "Connections open on a listener, those not among them that are closing to make room for others.",
        modes: Modes::All,
    },
    Family {
        name: "muru_connections_refused_total",
        kind: Kind::Counter,
        help: "Connections a listener refused, by reason: client_limit, overloaded (answered 503) or paused (closed).",
        modes: Modes::All,
    },
    Family {
        name: "muru_connections_closed_idle_total",
        kind: Kind::Counter,
        help: "Connections a listener closed because they had no request in progress for their keep-alive timeout.",
        modes: Modes::All,
    },
    Family {
        name: "muru_connections_evicted_total",
        kind: Kind::Counter,
        help: "Idle connections a listener closed to make room for new ones, with max_connections open.",
        modes: Modes::All,
    },
    Family {
        name: "muru_responses_stalled_total",
        kind: Kind::Counter,
        help: "Responses on a listener cut off because the client took nothing of them for their response idle timeout.",
        modes: Modes::All,
    },
    Family {
        name: "muru_accept_failures_total",
        kind: Kind::Counter,
        help: "Connections a listener could not accept, by reason: resources (the process or the system was out of open files, buffers or memory) or connection (the client had gone).",
        modes: Modes::All,
    },
    Family {
        name: "muru_tls_handshakes_total",
        kind: Kind::Counter,
        help: "TLS handshakes a listener began, by result: completed, failed or timed_out.",
        modes: Modes::All,
    },
    Family {
        name: "muru_tunnel_requests_total",
        kind: Kind::Counter,
        help: "Requests that arrived through a tunnel, by application, the tunnel's listener and status class, a development run's gate's own answers among them.",
        modes: Modes::All,
    },
    Family {
        name: "muru_tunnel_gate_total",
        kind: Kind::Counter,
        help: "What the tunnel's gate answered itself, by outcome: refused (no gate cookie), entered (an entry link used) or entry_refused (an entry link unknown, used or expired).",
        modes: Modes::Run,
    },
    Family {
        name: "muru_snapshot_version",
        kind: Kind::Gauge,
        help: "The routing snapshot in force at the edge.",
        modes: Modes::All,
    },
    Family {
        name: "muru_filesystem_size_bytes",
        kind: Kind::Gauge,
        help: "The size of each file system that directories Muru writes to are on, by its device and those directories.",
        modes: Modes::All,
    },
    Family {
        name: "muru_filesystem_avail_bytes",
        kind: Kind::Gauge,
        help: "The room left on each of those file systems for an unprivileged user.",
        modes: Modes::All,
    },
    Family {
        name: "muru_filesystem_inodes",
        kind: Kind::Gauge,
        help: "How many inodes each of those file systems has, where it counts them.",
        modes: Modes::All,
    },
    Family {
        name: "muru_filesystem_inodes_avail",
        kind: Kind::Gauge,
        help: "The inodes left on each of those file systems for an unprivileged user.",
        modes: Modes::All,
    },
    Family {
        name: "muru_cgroup_memory_max_bytes",
        kind: Kind::Gauge,
        help: "The memory limit of the cgroup the instance runs in, where it has one.",
        modes: Modes::DaemonAndServe,
    },
    Family {
        name: "muru_cgroup_memory_used_bytes",
        kind: Kind::Gauge,
        help: "The memory the cgroup the instance runs in uses, less inactive file pages.",
        modes: Modes::DaemonAndServe,
    },
    Family {
        name: "muru_cgroup_memory_headroom_bytes",
        kind: Kind::Gauge,
        help: "The memory the memory guard keeps free in the cgroup, where it has a limit.",
        modes: Modes::DaemonAndServe,
    },
    Family {
        name: "muru_cgroup_cpu_quota",
        kind: Kind::Gauge,
        help: "The CPU quota of the cgroup the instance runs in, in CPUs, where it has one.",
        modes: Modes::DaemonAndServe,
    },
    Family {
        name: "muru_cgroup_cpu_usage_seconds_total",
        kind: Kind::Counter,
        help: "The CPU time the cgroup the instance runs in has used.",
        modes: Modes::DaemonAndServe,
    },
    Family {
        name: "muru_cgroup_cpu_periods_total",
        kind: Kind::Counter,
        help: "The enforcement periods of the cgroup's CPU quota that have passed, where it has one.",
        modes: Modes::DaemonAndServe,
    },
    Family {
        name: "muru_cgroup_cpu_throttled_periods_total",
        kind: Kind::Counter,
        help: "The periods in which the cgroup used its whole CPU quota and was stopped.",
        modes: Modes::DaemonAndServe,
    },
    Family {
        name: "muru_cgroup_cpu_throttled_seconds_total",
        kind: Kind::Counter,
        help: "How long the cgroup's CPU quota has stopped it for.",
        modes: Modes::DaemonAndServe,
    },
    Family {
        name: "muru_budget_memory_bytes",
        kind: Kind::Gauge,
        help: "The memory limit of the node's budget, where it has one.",
        modes: Modes::DaemonAndServe,
    },
];

/// Section 13.10: each worker's requests completed, as the edge counts
/// them, for the live figures of `muructl status --processes`. This and
/// the other `LIVE_` samples are of no family, so the exposition never
/// writes them; they reach the daemon with the rest.
pub const LIVE_WORKER_REQUESTS: &str = "live_worker_requests_total";

/// Each worker's total-time histogram, likewise, with `_bucket` samples.
pub const LIVE_WORKER_DURATION: &str = "live_worker_duration_seconds";

/// Each worker's slots holding a request now.
pub const LIVE_WORKER_BUSY: &str = "live_worker_busy";

/// Each worker's slots.
pub const LIVE_WORKER_SLOTS: &str = "live_worker_slots";

/// The histogram buckets in seconds, each with the `le` label it is
/// written with; the +Inf bucket is implied.
const BUCKETS: [(f64, &str); 17] = [
    (0.001, "0.001"),
    (0.0025, "0.0025"),
    (0.005, "0.005"),
    (0.01, "0.01"),
    (0.025, "0.025"),
    (0.05, "0.05"),
    (0.1, "0.1"),
    (0.25, "0.25"),
    (0.5, "0.5"),
    (1.0, "1"),
    (2.5, "2.5"),
    (5.0, "5"),
    (10.0, "10"),
    (30.0, "30"),
    (60.0, "60"),
    (120.0, "120"),
    (300.0, "300"),
];

/// The buckets of the histograms of the client's part of a request and of
/// opening a connection, in seconds, with their `le` labels: those of
/// `BUCKETS` to 10 seconds, with six below a millisecond before them.
const FINE_BUCKETS: [(f64, &str); 19] = [
    (0.00001, "0.00001"),
    (0.000025, "0.000025"),
    (0.00005, "0.00005"),
    (0.0001, "0.0001"),
    (0.00025, "0.00025"),
    (0.0005, "0.0005"),
    (0.001, "0.001"),
    (0.0025, "0.0025"),
    (0.005, "0.005"),
    (0.01, "0.01"),
    (0.025, "0.025"),
    (0.05, "0.05"),
    (0.1, "0.1"),
    (0.25, "0.25"),
    (0.5, "0.5"),
    (1.0, "1"),
    (2.5, "2.5"),
    (5.0, "5"),
    (10.0, "10"),
];

/// The buckets of the histograms of what a request waited for where its
/// worker measures a wait, in seconds, with their `le` labels: those of
/// `FINE_BUCKETS` with two below them, since most requests of a worker
/// that is not held up wait a few microseconds or none, and a bucket
/// from 10 microseconds would say nothing of them.
const FINEST_BUCKETS: [(f64, &str); 21] = [
    (0.000001, "0.000001"),
    (0.000005, "0.000005"),
    (0.00001, "0.00001"),
    (0.000025, "0.000025"),
    (0.00005, "0.00005"),
    (0.0001, "0.0001"),
    (0.00025, "0.00025"),
    (0.0005, "0.0005"),
    (0.001, "0.001"),
    (0.0025, "0.0025"),
    (0.005, "0.005"),
    (0.01, "0.01"),
    (0.025, "0.025"),
    (0.05, "0.05"),
    (0.1, "0.1"),
    (0.25, "0.25"),
    (0.5, "0.5"),
    (1.0, "1"),
    (2.5, "2.5"),
    (5.0, "5"),
    (10.0, "10"),
];

/// The buckets of the histograms of a request's phases, of all it waited
/// and of its CPU time: those of `FINEST_BUCKETS`, and above them those of
/// `BUCKETS`, since any of the three may take minutes and the phases are
/// to agree with the request's duration (issue 1455).
const PHASE_BUCKETS: [(f64, &str); 25] = [
    (0.000001, "0.000001"),
    (0.000005, "0.000005"),
    (0.00001, "0.00001"),
    (0.000025, "0.000025"),
    (0.00005, "0.00005"),
    (0.0001, "0.0001"),
    (0.00025, "0.00025"),
    (0.0005, "0.0005"),
    (0.001, "0.001"),
    (0.0025, "0.0025"),
    (0.005, "0.005"),
    (0.01, "0.01"),
    (0.025, "0.025"),
    (0.05, "0.05"),
    (0.1, "0.1"),
    (0.25, "0.25"),
    (0.5, "0.5"),
    (1.0, "1"),
    (2.5, "2.5"),
    (5.0, "5"),
    (10.0, "10"),
    (30.0, "30"),
    (60.0, "60"),
    (120.0, "120"),
    (300.0, "300"),
];

/// The largest bound of the request duration histograms, in seconds:
/// a percentile past it reads as over it.
pub const LARGEST_BUCKET_SECONDS: f64 = BUCKETS[BUCKETS.len() - 1].0;

/// The buckets of a WebSocket's lifetime, in seconds: from a second to a
/// day.
const LIFETIME_BUCKETS: [(f64, &str); 9] = [
    (1.0, "1"),
    (10.0, "10"),
    (60.0, "60"),
    (300.0, "300"),
    (900.0, "900"),
    (1800.0, "1800"),
    (3600.0, "3600"),
    (14400.0, "14400"),
    (86400.0, "86400"),
];

/// Counts per bucket, with the sum and count of what was observed. A
/// bucket counts what is over the bound before its own, so that an
/// observation is one count, and the samples add up those before it.
#[derive(Debug, Clone)]
struct Histogram {
    bounds: &'static [(f64, &'static str)],
    counts: Vec<u64>,
    sum: f64,
    count: u64,
}

impl Default for Histogram {
    /// A histogram of request times.
    fn default() -> Self {
        Self::with(&BUCKETS)
    }
}

impl Histogram {
    fn with(bounds: &'static [(f64, &'static str)]) -> Self {
        Self {
            bounds,
            counts: vec![0; bounds.len()],
            sum: 0.0,
            count: 0,
        }
    }

    fn observe(&mut self, duration: Duration) {
        let seconds = duration.as_secs_f64();

        let bucket = self.bounds.partition_point(|(bound, _)| *bound < seconds);

        if let Some(count) = self.counts.get_mut(bucket) {
            *count += 1;
        }

        self.sum += seconds;
        self.count += 1;
    }

    fn samples(&self, name: &str, labels: &[(String, String)], into: &mut Vec<Sample>) {
        let mut within = 0;

        for ((_, le), count) in self.bounds.iter().zip(&self.counts) {
            within += count;
            let mut with_le = labels.to_vec();
            with_le.push(("le".to_owned(), (*le).to_owned()));
            into.push(Sample {
                name: format!("{name}_bucket"),
                labels: with_le,
                value: within as f64,
            });
        }

        let mut with_le = labels.to_vec();
        with_le.push(("le".to_owned(), "+Inf".to_owned()));
        into.push(Sample {
            name: format!("{name}_bucket"),
            labels: with_le,
            value: self.count as f64,
        });
        into.push(Sample {
            name: format!("{name}_sum"),
            labels: labels.to_vec(),
            value: self.sum,
        });
        into.push(Sample {
            name: format!("{name}_count"),
            labels: labels.to_vec(),
            value: self.count as f64,
        });
    }
}

/// The texts of a key, in the order it is sorted by, so that a request
/// can look up what it is counted under by its own texts. A key is made
/// of copies of them, and only the first request to be counted under one
/// needs it made: the rest would copy them only to compare them.
trait Texts<const N: usize> {
    fn texts(&self) -> [&str; N];
}

impl<const N: usize> Texts<N> for [&str; N] {
    fn texts(&self) -> [&str; N] {
        *self
    }
}

impl<const N: usize> PartialEq for dyn Texts<N> + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.texts() == other.texts()
    }
}

impl<const N: usize> Eq for dyn Texts<N> + '_ {}

impl<const N: usize> PartialOrd for dyn Texts<N> + '_ {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl<const N: usize> Ord for dyn Texts<N> + '_ {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.texts().cmp(&other.texts())
    }
}

/// Have a key be looked up by its texts, named in the order of its
/// fields, which is the one it is sorted by.
macro_rules! keyed_by_texts {
    ($key:ident, $count:literal, $($field:ident),+) => {
        impl Texts<$count> for $key {
            fn texts(&self) -> [&str; $count] {
                [$(&self.$field),+]
            }
        }

        impl<'a> Borrow<dyn Texts<$count> + 'a> for $key {
            fn borrow(&self) -> &(dyn Texts<$count> + 'a) {
                self
            }
        }

        impl From<[&str; $count]> for $key {
            fn from([$($field),+]: [&str; $count]) -> Self {
                Self {
                    $($field: $field.to_owned()),+
                }
            }
        }
    };
}

keyed_by_texts!(
    RequestKey,
    7,
    app,
    release,
    group,
    mount,
    status,
    reason,
    client_class
);
keyed_by_texts!(ReleaseKey, 2, app, release);
keyed_by_texts!(DurationKey, 3, app, release, group);
keyed_by_texts!(BytesKey, 3, app, release, listener);

/// What `map` has under the key of those texts, made if there is nothing
/// yet.
fn under<'m, K, V, const N: usize>(map: &'m mut BTreeMap<K, V>, texts: [&str; N]) -> &'m mut V
where
    K: Ord + for<'a> From<[&'a str; N]> + for<'a> Borrow<dyn Texts<N> + 'a>,
    V: Default,
{
    let known: &dyn Texts<N> = &texts;

    if !map.contains_key(known) {
        map.insert(K::from(texts), V::default());
    }

    map.get_mut(known)
        .expect("it was there or was just put there")
}

/// The labels of a completed request's counter.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct RequestKey {
    app: String,
    release: String,
    group: String,
    mount: String,
    status: String,
    reason: String,
    client_class: String,
}

/// The labels of a release's histograms and in-flight gauge.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct ReleaseKey {
    app: String,
    release: String,
}

impl ReleaseKey {
    fn labels(&self) -> Vec<(String, String)> {
        vec![
            ("app".to_owned(), self.app.clone()),
            ("release".to_owned(), self.release.clone()),
        ]
    }
}

/// The labels of a group's request histograms.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct DurationKey {
    app: String,
    release: String,
    group: String,
}

impl DurationKey {
    fn labels(&self) -> Vec<(String, String)> {
        vec![
            ("app".to_owned(), self.app.clone()),
            ("release".to_owned(), self.release.clone()),
            ("group".to_owned(), self.group.clone()),
        ]
    }
}

/// The labels of the counts of bytes.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct BytesKey {
    app: String,
    release: String,
    listener: String,
}

/// The labels of a WebSocket's gauge: where it was routed.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SocketKey {
    /// The application.
    pub app: String,
    /// The release.
    pub release: String,
    /// The worker group.
    pub group: String,
    /// The mount.
    pub mount: String,
}

impl SocketKey {
    fn labels(&self) -> Vec<(String, String)> {
        vec![
            ("app".to_owned(), self.app.clone()),
            ("release".to_owned(), self.release.clone()),
            ("group".to_owned(), self.group.clone()),
            ("mount".to_owned(), self.mount.clone()),
        ]
    }
}

/// A group's request histograms, a phase each.
#[derive(Debug, Default, Clone)]
struct Durations {
    queue: Histogram,
    application: Histogram,
    /// The total time of the requests a worker or an upstream took.
    served: Histogram,
    /// The total time of every request.
    total: Histogram,
}

/// A group's histograms of its requests' phases (section 11.1), one for
/// each name of `Phases::NAMES`, in that order.
#[derive(Debug, Clone)]
struct PhaseTimes([Histogram; Phases::NAMES.len()]);

impl Default for PhaseTimes {
    fn default() -> Self {
        Self(std::array::from_fn(|_| Histogram::with(&PHASE_BUCKETS)))
    }
}

/// A group's histograms of what the requests its workers served waited
/// before them (section 11.1): for a worker, which is the `queue` phase
/// of the phase family in its buckets, and in all.
#[derive(Debug, Clone)]
struct Waited {
    queue: Histogram,
    all: Histogram,
}

impl Default for Waited {
    fn default() -> Self {
        Self {
            queue: Histogram::with(&PHASE_BUCKETS),
            all: Histogram::with(&PHASE_BUCKETS),
        }
    }
}

impl PhaseTimes {
    fn observe(&mut self, phases: &Phases) {
        for (histogram, (_, time)) in self.0.iter_mut().zip(phases.named()) {
            if let Some(time) = time {
                histogram.observe(time);
            }
        }
    }
}

/// A group's histograms of what its requests waited for where their
/// worker measures a wait (section 5.3).
#[derive(Debug, Clone)]
struct WaitTimes {
    gil_wait: Histogram,
    gc_pause: Histogram,
    loop_held: Histogram,
}

impl Default for WaitTimes {
    fn default() -> Self {
        Self {
            gil_wait: Histogram::with(&FINEST_BUCKETS),
            gc_pause: Histogram::with(&FINEST_BUCKETS),
            loop_held: Histogram::with(&FINEST_BUCKETS),
        }
    }
}

impl WaitTimes {
    fn observe(&mut self, waits: &Waits) {
        for (histogram, wait) in [
            (&mut self.gil_wait, waits.gil_wait),
            (&mut self.gc_pause, waits.gc_pause),
            (&mut self.loop_held, waits.loop_held),
        ] {
            if let Some(wait) = wait {
                histogram.observe(wait);
            }
        }
    }
}

/// A group's histograms of the stretches of its requests that were
/// their clients' (section 11.1).
#[derive(Debug, Clone)]
struct ClientSeconds {
    read: Histogram,
    send_blocked: Histogram,
}

impl Default for ClientSeconds {
    fn default() -> Self {
        Self {
            read: Histogram::with(&FINE_BUCKETS),
            send_blocked: Histogram::with(&FINE_BUCKETS),
        }
    }
}

impl ClientSeconds {
    fn observe(&mut self, times: &ClientTimes) {
        for (histogram, time) in [
            (&mut self.read, times.read),
            (&mut self.send_blocked, times.send_blocked),
        ] {
            if let Some(time) = time {
                histogram.observe(time);
            }
        }
    }
}

#[derive(Debug, Default)]
struct Inner {
    requests: BTreeMap<RequestKey, u64>,
    groups: BTreeMap<DurationKey, Group>,
    in_flight: BTreeMap<ReleaseKey, i64>,
    /// WebSockets open, by where they were routed.
    websockets: BTreeMap<SocketKey, i64>,
    /// WebSockets closed, by where, which side closed and how.
    websockets_closed: BTreeMap<(SocketKey, &'static str, &'static str), u64>,
    /// How long WebSockets stayed open, by group.
    websocket_lifetimes: BTreeMap<DurationKey, Histogram>,
    /// Authentication sub-requests by result (section 4.16).
    auth: BTreeMap<String, u64>,
    rate_limited: BTreeMap<(String, String, String), u64>,
    /// TLS handshakes by listener and result (section 4.3).
    tls_handshakes: BTreeMap<(String, &'static str), u64>,
    accept_failures: BTreeMap<(String, &'static str), u64>,
    /// Requests that arrived through a tunnel, by application, the
    /// tunnel's listener and status class (sections 13.17 and 13.18).
    tunnel_requests: BTreeMap<(String, String, String), u64>,
    /// Body bytes received from clients and sent to them, by
    /// application, release and listener.
    bytes: BTreeMap<BytesKey, (u64, u64)>,
}

/// What the requests of one group add up to. Kept together, so that a
/// request finds its group once.
#[derive(Debug, Default)]
struct Group {
    durations: Durations,
    /// Where the requests' time went, once one of them said.
    phases: Option<PhaseTimes>,
    /// What the requests waited for, likewise.
    waits: Option<WaitTimes>,
    /// The CPU time the requests used on application threads; none while
    /// no request was on one.
    cpu: Option<Histogram>,
    /// What the requests a worker served waited before it and in all.
    waited: Option<Waited>,
    /// The stretches that were the clients'.
    clients: Option<ClientSeconds>,
    /// Requests sent to a second worker (section 4.8).
    retries: u64,
    /// Requests each worker completed and their total times, by the
    /// worker's index (section 13.10).
    workers: BTreeMap<usize, (u64, Histogram)>,
    /// Requests handed across in the worker, by the interface they were
    /// handed to (section 6.14).
    handoffs: BTreeMap<&'static str, u64>,
}

/// The request metrics of one edge, fed by the access log as each request
/// completes.
#[derive(Debug, Default)]
pub struct Metrics {
    inner: Mutex<Inner>,
    /// Access log lines dropped while the writer was behind, shared with
    /// the writer so it can say how many.
    access_log_dropped: Arc<AtomicU64>,
}

impl Metrics {
    /// Count an access log line dropped because the writer was behind.
    pub fn count_access_log_dropped(&self) {
        self.access_log_dropped.fetch_add(1, Ordering::Relaxed);
    }

    /// The count of dropped access log lines, for the writer.
    pub fn access_log_dropped(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.access_log_dropped)
    }

    /// Count a request the edge has taken, until `finish` with the same
    /// labels.
    pub fn begin(&self, app: &str, release: &str) {
        let mut inner = self.inner.lock().expect("metrics poisoned");
        *under(&mut inner.in_flight, [app, release]) += 1;
    }

    /// The request begun with these labels has been answered.
    pub fn finish(&self, app: &str, release: &str) {
        let mut inner = self.inner.lock().expect("metrics poisoned");
        *under(&mut inner.in_flight, [app, release]) -= 1;
    }

    /// Requests taken and not yet answered, across every release: what
    /// `muru_requests_in_flight` sums to. A WebSocket counts until the
    /// application accepts it, then is open rather than in flight.
    pub fn in_flight(&self) -> usize {
        let inner = self.inner.lock().expect("metrics poisoned");
        inner
            .in_flight
            .values()
            .map(|count| usize::try_from(*count).unwrap_or(0))
            .sum()
    }

    /// Count a completed request and observe its timings. The queue and
    /// application times are observed only when a worker served it, and
    /// the time as `served` when a worker or an upstream did.
    pub fn observe(&self, record: &Record) {
        let status = match record.status / 100 {
            1 => "1xx",
            2 => "2xx",
            3 => "3xx",
            4 => "4xx",
            5 => "5xx",
            other => &format!("{other}xx"),
        };

        let mut inner = self.inner.lock().expect("metrics poisoned");
        *under(
            &mut inner.requests,
            [
                &record.app,
                &record.release,
                &record.group,
                &record.mount,
                status,
                &record.reason,
                &record.client_class,
            ],
        ) += 1;

        // Sections 13.17 and 13.18: a tunnel's traffic has a family of
        // its own, so the main one takes no listener label. A daemon's
        // tunnel carries every application of the node and a daemon may
        // have several, so the family says which of each.

        if crate::tunnel::names(&record.listener) {
            let key = (
                record.app.clone(),
                record.listener.clone(),
                status.to_owned(),
            );
            *inner.tunnel_requests.entry(key).or_default() += 1;
        }

        let bytes = under(
            &mut inner.bytes,
            [&record.app, &record.release, &record.listener],
        );
        bytes.0 += record.received;
        bytes.1 += record.bytes;

        let group = under(
            &mut inner.groups,
            [&record.app, &record.release, &record.group],
        );
        group.retries += u64::from(record.retried);

        if let Some(handoff) = record.handoff {
            *group.handoffs.entry(handoff).or_default() += 1;
        }

        if let Some(index) = record.worker
            && record.websocket.is_none()
        {
            let worker = group.workers.entry(index).or_default();
            worker.0 += 1;
            worker.1.observe(record.total);
        }

        if record.phases != Phases::default() {
            group.phases.get_or_insert_default().observe(&record.phases);
        }

        if record.waits != Waits::default() {
            group.waits.get_or_insert_default().observe(&record.waits);
        }

        if let Some(cpu) = record.cpu {
            group
                .cpu
                .get_or_insert_with(|| Histogram::with(&PHASE_BUCKETS))
                .observe(cpu);
        }

        if record.client_times != ClientTimes::default() {
            group
                .clients
                .get_or_insert_default()
                .observe(&record.client_times);
        }

        group.durations.total.observe(record.total);

        if record.worker.is_some() || record.upstream {
            group.durations.served.observe(record.total);
        }

        if record.worker.is_some() {
            let waited = group.waited.get_or_insert_default();
            waited.queue.observe(record.queue);
            waited.all.observe(record.waited());
            group.durations.queue.observe(record.queue);
            group.durations.application.observe(record.application);
        }
    }

    /// Count a WebSocket as open, from its handshake until `close_websocket`.
    pub fn open_websocket(&self, key: &SocketKey) {
        let mut inner = self.inner.lock().expect("metrics poisoned");
        *inner.websockets.entry(key.clone()).or_default() += 1;
    }

    /// The WebSocket opened with this key has closed: `by` the client,
    /// the application or the edge, `how` as one of a fixed set of
    /// outcomes, after `lifetime`.
    pub fn close_websocket(
        &self,
        key: &SocketKey,
        by: &'static str,
        how: &'static str,
        lifetime: Duration,
    ) {
        let mut inner = self.inner.lock().expect("metrics poisoned");
        *inner.websockets.entry(key.clone()).or_default() -= 1;
        *inner
            .websockets_closed
            .entry((key.clone(), by, how))
            .or_default() += 1;
        inner
            .websocket_lifetimes
            .entry(DurationKey {
                app: key.app.clone(),
                release: key.release.clone(),
                group: key.group.clone(),
            })
            .or_insert_with(|| Histogram::with(&LIFETIME_BUCKETS))
            .observe(lifetime);
    }

    /// Count the bytes a WebSocket received from its client and sent to
    /// it, when it closes, under the labels of its handshake's record.
    pub fn count_websocket_bytes(&self, record: &Record, received: u64, sent: u64) {
        let mut inner = self.inner.lock().expect("metrics poisoned");
        let bytes = under(
            &mut inner.bytes,
            [&record.app, &record.release, &record.listener],
        );
        bytes.0 += received;
        bytes.1 += sent;
    }

    /// Count an authentication sub-request (section 4.16) by its result:
    /// allowed, cached, denied or unavailable.
    pub fn count_auth(&self, result: &str) {
        let mut inner = self.inner.lock().expect("metrics poisoned");
        *inner.auth.entry(result.to_owned()).or_default() += 1;
    }

    /// Count a rate limit's decision about a request (section 4.15):
    /// `rejected`, `delayed` or `logged`.
    pub fn count_rate_limit(&self, limit: &str, client_class: &str, action: &str) {
        let mut inner = self.inner.lock().expect("metrics poisoned");
        let key = (limit.to_owned(), client_class.to_owned(), action.to_owned());
        *inner.rate_limited.entry(key).or_default() += 1;
    }

    /// Count a TLS handshake on a listener (section 4.3) by its result:
    /// `completed`, `failed` or `timed_out`.
    pub fn count_tls_handshake(&self, listener: &str, result: &'static str) {
        let mut inner = self.inner.lock().expect("metrics poisoned");
        *inner
            .tls_handshakes
            .entry((listener.to_owned(), result))
            .or_default() += 1;
    }

    /// Count a connection a listener could not accept (section 4.18,
    /// issue 1356) by what the failure was about: `resources` or
    /// `connection`.
    pub fn count_accept_failure(&self, listener: &str, reason: &'static str) {
        let mut inner = self.inner.lock().expect("metrics poisoned");
        *inner
            .accept_failures
            .entry((listener.to_owned(), reason))
            .or_default() += 1;
    }

    /// Every sample of the request metrics.
    pub fn samples(&self) -> Vec<Sample> {
        let inner = self.inner.lock().expect("metrics poisoned");
        let mut samples = Vec::new();

        for (key, count) in &inner.requests {
            samples.push(Sample {
                name: "muru_requests_total".to_owned(),
                labels: vec![
                    ("app".to_owned(), key.app.clone()),
                    ("release".to_owned(), key.release.clone()),
                    ("group".to_owned(), key.group.clone()),
                    ("mount".to_owned(), key.mount.clone()),
                    ("status".to_owned(), key.status.clone()),
                    ("reason".to_owned(), key.reason.clone()),
                    ("client_class".to_owned(), key.client_class.clone()),
                ],
                value: *count as f64,
            });
        }

        for (key, group) in &inner.groups {
            let durations = &group.durations;

            for (phase, histogram) in [
                ("queue", &durations.queue),
                ("application", &durations.application),
                ("served", &durations.served),
                ("total", &durations.total),
            ] {
                let mut labels = key.labels();
                labels.push(("phase".to_owned(), phase.to_owned()));
                histogram.samples("muru_request_duration_seconds", &labels, &mut samples);
            }
        }

        for (key, phases) in groups(&inner, |group| group.phases.as_ref()) {
            for (phase, histogram) in Phases::NAMES.iter().zip(&phases.0) {
                // A phase no request of the group has had, as the event
                // loop's for a WSGI group, has no series.

                if histogram.count == 0 {
                    continue;
                }

                let mut labels = key.labels();
                labels.push(("phase".to_owned(), (*phase).to_owned()));
                histogram.samples("muru_request_phase_seconds", &labels, &mut samples);
            }
        }

        // The wait for a worker is a phase of this family too, in its
        // buckets, as well as of the older one in its own.

        for (key, waited) in groups(&inner, |group| group.waited.as_ref()) {
            let mut labels = key.labels();
            labels.push(("phase".to_owned(), "queue".to_owned()));
            waited
                .queue
                .samples("muru_request_phase_seconds", &labels, &mut samples);
        }

        for (key, waits) in groups(&inner, |group| group.waits.as_ref()) {
            for (name, histogram) in [
                ("muru_request_gil_wait_seconds", &waits.gil_wait),
                ("muru_request_gc_pause_seconds", &waits.gc_pause),
                ("muru_request_loop_held_seconds", &waits.loop_held),
            ] {
                // A wait none of the group's requests could have, as the
                // GIL's on a build without one, has no series.

                if histogram.count > 0 {
                    histogram.samples(name, &key.labels(), &mut samples);
                }
            }
        }

        for (key, histogram) in groups(&inner, |group| group.cpu.as_ref()) {
            histogram.samples("muru_request_cpu_seconds", &key.labels(), &mut samples);
        }

        for (key, waited) in groups(&inner, |group| group.waited.as_ref()) {
            waited
                .all
                .samples("muru_request_wait_seconds", &key.labels(), &mut samples);
        }

        for (key, clients) in groups(&inner, |group| group.clients.as_ref()) {
            for (name, histogram) in [
                ("muru_request_read_seconds", &clients.read),
                ("muru_response_send_blocked_seconds", &clients.send_blocked),
            ] {
                // A group none of whose requests had the time measured
                // has no series: one served only over HTTP/2, or whose
                // responses each went in one piece.

                if histogram.count > 0 {
                    histogram.samples(name, &key.labels(), &mut samples);
                }
            }
        }

        for (key, group) in &inner.groups {
            // A group with no request sent again has no series.

            if group.retries == 0 {
                continue;
            }

            samples.push(Sample {
                name: "muru_request_retries_total".to_owned(),
                labels: key.labels(),
                value: group.retries as f64,
            });
        }

        samples.push(Sample {
            name: "muru_access_log_dropped_total".to_owned(),
            labels: Vec::new(),
            value: self.access_log_dropped.load(Ordering::Relaxed) as f64,
        });

        for (key, count) in &inner.in_flight {
            samples.push(Sample {
                name: "muru_requests_in_flight".to_owned(),
                labels: key.labels(),
                value: *count as f64,
            });
        }

        for (key, count) in &inner.websockets {
            samples.push(Sample {
                name: "muru_websocket_connections".to_owned(),
                labels: key.labels(),
                value: *count as f64,
            });
        }

        for ((key, by, how), count) in &inner.websockets_closed {
            let mut labels = key.labels();
            labels.push(("by".to_owned(), (*by).to_owned()));
            labels.push(("close".to_owned(), (*how).to_owned()));
            samples.push(Sample {
                name: "muru_websockets_closed_total".to_owned(),
                labels,
                value: *count as f64,
            });
        }

        for (key, histogram) in &inner.websocket_lifetimes {
            histogram.samples(
                "muru_websocket_duration_seconds",
                &key.labels(),
                &mut samples,
            );
        }

        let handoffs = inner.groups.iter().flat_map(|(key, group)| {
            group
                .handoffs
                .iter()
                .map(move |(to, count)| (key, to, count))
        });

        for (key, to, count) in handoffs {
            let mut labels = key.labels();
            labels.push(("to".to_owned(), (*to).to_owned()));
            samples.push(Sample {
                name: "muru_handoffs_total".to_owned(),
                labels,
                value: *count as f64,
            });
        }

        for (result, count) in &inner.auth {
            samples.push(Sample {
                name: "muru_auth_requests_total".to_owned(),
                labels: vec![("result".to_owned(), result.clone())],
                value: *count as f64,
            });
        }

        for ((limit, client_class, action), count) in &inner.rate_limited {
            samples.push(Sample {
                name: "muru_rate_limited_total".to_owned(),
                labels: vec![
                    ("limit".to_owned(), limit.clone()),
                    ("client_class".to_owned(), client_class.clone()),
                    ("action".to_owned(), action.clone()),
                ],
                value: *count as f64,
            });
        }

        for (key, (received, sent)) in &inner.bytes {
            let labels = [
                ("app", key.app.as_str()),
                ("release", key.release.as_str()),
                ("listener", key.listener.as_str()),
            ];
            samples.push(Sample::new(
                "muru_request_bytes_total",
                &labels,
                *received as f64,
            ));
            samples.push(Sample::new(
                "muru_response_bytes_total",
                &labels,
                *sent as f64,
            ));
        }

        let workers = inner.groups.iter().flat_map(|(key, group)| {
            group
                .workers
                .iter()
                .map(move |(index, counted)| (key, index, counted))
        });

        for (key, index, (count, histogram)) in workers {
            let mut labels = key.labels();
            labels.push(("worker".to_owned(), index.to_string()));
            samples.push(Sample {
                name: LIVE_WORKER_REQUESTS.to_owned(),
                labels: labels.clone(),
                value: *count as f64,
            });
            histogram.samples(LIVE_WORKER_DURATION, &labels, &mut samples);
        }

        for ((app, listener, status), count) in &inner.tunnel_requests {
            samples.push(Sample::new(
                crate::tunnel::REQUESTS,
                &[
                    ("app", app.as_str()),
                    ("listener", listener.as_str()),
                    ("status", status.as_str()),
                ],
                *count as f64,
            ));
        }

        for ((listener, result), count) in &inner.tls_handshakes {
            samples.push(Sample {
                name: "muru_tls_handshakes_total".to_owned(),
                labels: vec![
                    ("listener".to_owned(), listener.clone()),
                    ("result".to_owned(), (*result).to_owned()),
                ],
                value: *count as f64,
            });
        }

        for ((listener, reason), count) in &inner.accept_failures {
            samples.push(Sample {
                name: "muru_accept_failures_total".to_owned(),
                labels: vec![
                    ("listener".to_owned(), listener.clone()),
                    ("reason".to_owned(), (*reason).to_owned()),
                ],
                value: *count as f64,
            });
        }

        samples
    }
}

/// A worker's samples of what it has loaded (issue 753): the modules it
/// has loaded for the first time since the fork and their time, and how
/// long it took to load the application itself when it did.
pub fn module_samples(
    labels: &[(&str, &str)],
    modules: u64,
    modules_us: u64,
    load_us: u64,
) -> Vec<Sample> {
    let mut samples = vec![
        Sample::new("muru_worker_modules_loaded_total", labels, modules as f64),
        Sample::new(
            "muru_worker_module_load_seconds_total",
            labels,
            modules_us as f64 / 1e6,
        ),
    ];

    if load_us > 0 {
        samples.push(Sample::new(
            "muru_worker_load_seconds",
            labels,
            load_us as f64 / 1e6,
        ));
    }

    samples
}

/// A worker's cumulative histogram over the worker protocol's signal
/// bounds (section 7.3), as the samples of a Prometheus histogram:
/// `counts` holds the count at or below each bound and then the count of
/// all, and `sum_us` the sum of the observations in microseconds. Counts
/// over the earlier bounds are given with those; of any other shape, or
/// without an observation, they give no samples.
pub fn signal_histogram(
    name: &str,
    labels: &[(&str, &str)],
    counts: &[u64],
    sum_us: u64,
) -> Vec<Sample> {
    let mut samples = Vec::new();

    let (Some(&total), Some(bounds)) =
        (counts.last(), muru_proto::worker::v1::signal_bounds(counts))
    else {
        return samples;
    };

    if total == 0 {
        return samples;
    }

    let owned: Vec<(String, String)> = labels
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();

    for (bound, count) in bounds.iter().zip(counts) {
        let mut with_le = owned.clone();
        with_le.push(("le".to_owned(), number(*bound as f64 / 1_000_000.0)));
        samples.push(Sample {
            name: format!("{name}_bucket"),
            labels: with_le,
            value: *count as f64,
        });
    }

    let mut with_le = owned.clone();
    with_le.push(("le".to_owned(), "+Inf".to_owned()));
    samples.push(Sample {
        name: format!("{name}_bucket"),
        labels: with_le,
        value: total as f64,
    });
    samples.push(Sample {
        name: format!("{name}_sum"),
        labels: owned.clone(),
        value: sum_us as f64 / 1_000_000.0,
    });
    samples.push(Sample {
        name: format!("{name}_count"),
        labels: owned,
        value: total as f64,
    });
    samples
}

/// Each group that has what `part` takes of it, with that.
fn groups<'a, T: 'a>(
    inner: &'a Inner,
    part: impl Fn(&'a Group) -> Option<&'a T> + 'a,
) -> impl Iterator<Item = (&'a DurationKey, &'a T)> {
    inner
        .groups
        .iter()
        .filter_map(move |(key, group)| Some((key, part(group)?)))
}

/// How opening a connection to a worker went (section 11.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectOutcome {
    /// Connected, and the worker answered HELLO.
    Ok,
    /// The socket could not be connected to.
    Refused,
    /// No HELLO within the time allowed.
    Timeout,
    /// Connected, and then anything else: the worker closed, or
    /// answered something that is not a HELLO.
    Error,
}

impl ConnectOutcome {
    /// Every outcome with the value of its `outcome` label, in the
    /// order the series are written.
    const ALL: [(Self, &'static str); 4] = [
        (Self::Ok, "ok"),
        (Self::Refused, "refused"),
        (Self::Timeout, "timeout"),
        (Self::Error, "error"),
    ];
}

/// The connections the edge has opened to one group's workers: how
/// each went, and how long those that connected took.
#[derive(Debug)]
pub struct ConnectTally {
    outcomes: [AtomicU64; ConnectOutcome::ALL.len()],
    times: Mutex<Histogram>,
}

impl Default for ConnectTally {
    fn default() -> Self {
        Self {
            outcomes: Default::default(),
            times: Mutex::new(Histogram::with(&FINE_BUCKETS)),
        }
    }
}

impl ConnectTally {
    /// Count a connection that went as `outcome` after `took`, which
    /// is observed for one that connected.
    pub fn count(&self, outcome: ConnectOutcome, took: Duration) {
        let index = ConnectOutcome::ALL
            .iter()
            .position(|(known, _)| *known == outcome)
            .expect("every outcome is listed");

        self.outcomes[index].fetch_add(1, Ordering::Relaxed);

        if outcome == ConnectOutcome::Ok {
            self.times
                .lock()
                .expect("connect times poisoned")
                .observe(took);
        }
    }

    /// How many connections went as `outcome`.
    pub fn counted(&self, outcome: ConnectOutcome) -> u64 {
        ConnectOutcome::ALL
            .iter()
            .position(|(known, _)| *known == outcome)
            .map_or(0, |index| self.outcomes[index].load(Ordering::Relaxed))
    }

    /// `muru_link_connects_total` for each outcome there has been, and
    /// `muru_link_connect_seconds` once a connection has been opened.
    fn samples(&self, labels: &[(String, String)], into: &mut Vec<Sample>) {
        for (index, (_, outcome)) in ConnectOutcome::ALL.iter().enumerate() {
            let count = self.outcomes[index].load(Ordering::Relaxed);

            if count > 0 {
                let mut with_outcome = labels.to_vec();
                with_outcome.push(("outcome".to_owned(), (*outcome).to_owned()));
                into.push(Sample {
                    name: "muru_link_connects_total".to_owned(),
                    labels: with_outcome,
                    value: count as f64,
                });
            }
        }

        let times = self.times.lock().expect("connect times poisoned");

        if times.count > 0 {
            times.samples("muru_link_connect_seconds", labels, into);
        }
    }
}

/// Section 11.1: the connections the edge opens to its workers, by
/// group. A pool is made again with every routing table, and its
/// workers come and go, so the counts are kept here, where they only
/// grow. One edge runs in a process, so one record serves.
pub static CONNECTS: Connects = Connects {
    groups: Mutex::new(BTreeMap::new()),
};

/// Each group's tally of the connections opened to its workers.
pub struct Connects {
    groups: Mutex<BTreeMap<GroupKey, Arc<ConnectTally>>>,
}

impl Connects {
    /// The tally of a group, made the first time it is asked for.
    pub fn tally(&self, app: &str, release: &str, group: &str) -> Arc<ConnectTally> {
        let key = (app.to_owned(), release.to_owned(), group.to_owned());
        Arc::clone(
            self.groups
                .lock()
                .expect("connects poisoned")
                .entry(key)
                .or_default(),
        )
    }

    /// `muru_link_connects_total` and `muru_link_connect_seconds` for
    /// every group a connection has been opened for.
    pub fn samples(&self) -> Vec<Sample> {
        let groups = self.groups.lock().expect("connects poisoned");
        let mut samples = Vec::new();

        for ((app, release, group), tally) in groups.iter() {
            let labels = [
                ("app".to_owned(), app.clone()),
                ("release".to_owned(), release.clone()),
                ("group".to_owned(), group.clone()),
            ];
            tally.samples(&labels, &mut samples);
        }

        samples
    }
}

/// The time requests have waited for a slot of one group's workers, by
/// the side they waited for, added up over the requests as it passes.
#[derive(Debug, Default)]
pub struct QueueTally {
    sides: Mutex<BTreeMap<&'static str, Queue>>,
    /// The requests that were not let wait, by the limit that refused
    /// them, in the order of `queue::Limit::ALL`.
    refused: [AtomicU64; 4],
}

/// The requests that wait for one side now, and what all have waited
/// until `since`.
#[derive(Debug, Default)]
struct Queue {
    waited: Duration,
    waiting: u32,
    since: Option<Instant>,
}

impl Queue {
    /// What the requests have waited by `now`, those that wait still
    /// included.
    fn by(&self, now: Instant) -> Duration {
        let since = self.since.unwrap_or(now);
        self.waited + now.saturating_duration_since(since) * self.waiting
    }

    /// As many requests as `waiting` wait from `now` on.
    fn change(&mut self, now: Instant, waiting: u32) {
        self.waited = self.by(now);
        self.since = Some(now);
        self.waiting = waiting;
    }
}

impl QueueTally {
    fn sides(&self) -> std::sync::MutexGuard<'_, BTreeMap<&'static str, Queue>> {
        self.sides.lock().expect("queue poisoned")
    }

    /// The group's workers have this side, so it has a series though no
    /// request has waited for it.
    pub fn has(&self, side: &'static str) {
        self.sides().entry(side).or_default();
    }

    /// The side a request for a group with no workers waits for, which
    /// is known when those it had before had one side. Empty otherwise.
    pub fn only_side(&self) -> &'static str {
        let sides = self.sides();
        let mut known = sides.keys().filter(|side| !side.is_empty());

        match (known.next(), known.next()) {
            (Some(side), None) => side,
            _ => "",
        }
    }

    /// A request waits for the side from now until what is returned is
    /// dropped.
    pub fn wait(self: &Arc<Self>, side: &'static str) -> Queued {
        let now = Instant::now();
        let mut sides = self.sides();
        let queue = sides.entry(side).or_default();
        queue.change(now, queue.waiting + 1);

        Queued {
            tally: Arc::clone(self),
            side,
        }
    }

    /// A request was not let wait, by this limit (issue 1509).
    pub fn refuse(&self, limit: crate::queue::Limit) {
        self.refused[limit as usize].fetch_add(1, Ordering::Relaxed);
    }

    /// How many requests wait for the side now, and how long all that
    /// have waited for it did.
    #[cfg(test)]
    pub fn counted(&self, side: &'static str) -> (u32, Duration) {
        self.sides()
            .get(side)
            .map(|queue| (queue.waiting, queue.by(Instant::now())))
            .unwrap_or_default()
    }

    /// `muru_queue_waiting_seconds_total` for each side, and
    /// `muru_queue_refused_total` for each limit.
    fn samples(&self, labels: &[(String, String)], into: &mut Vec<Sample>) {
        let now = Instant::now();

        for (side, queue) in self.sides().iter() {
            let mut with_side = labels.to_vec();
            with_side.push(("side".to_owned(), (*side).to_owned()));
            into.push(Sample {
                name: "muru_queue_waiting_seconds_total".to_owned(),
                labels: with_side,
                value: queue.by(now).as_secs_f64(),
            });
        }

        for (limit, refused) in crate::queue::Limit::ALL.iter().zip(&self.refused) {
            let mut with_limit = labels.to_vec();
            with_limit.push(("limit".to_owned(), limit.name().to_owned()));
            into.push(Sample {
                name: "muru_queue_refused_total".to_owned(),
                labels: with_limit,
                value: refused.load(Ordering::Relaxed) as f64,
            });
        }
    }
}

/// A request's wait for a slot, counted in its group's tally until this
/// is dropped.
#[derive(Debug)]
pub struct Queued {
    tally: Arc<QueueTally>,
    side: &'static str,
}

impl Drop for Queued {
    fn drop(&mut self) {
        let now = Instant::now();
        let mut sides = self.tally.sides();

        if let Some(queue) = sides.get_mut(self.side) {
            queue.change(now, queue.waiting.saturating_sub(1));
        }
    }
}

/// Section 11.1: the waits for a slot, by group, kept here for the
/// reason `CONNECTS` is.
pub static QUEUES: Queues = Queues {
    groups: Mutex::new(BTreeMap::new()),
};

/// Each group's tally of the waits for a slot of its workers.
pub struct Queues {
    groups: Mutex<BTreeMap<GroupKey, Arc<QueueTally>>>,
}

impl Queues {
    /// The tally of a group, made the first time it is asked for.
    pub fn tally(&self, app: &str, release: &str, group: &str) -> Arc<QueueTally> {
        let key = (app.to_owned(), release.to_owned(), group.to_owned());
        Arc::clone(
            self.groups
                .lock()
                .expect("queues poisoned")
                .entry(key)
                .or_default(),
        )
    }

    /// The waits and the refusals of every group there has been. The
    /// group of no application, which an edge with no routing yet has, is
    /// left out.
    fn samples(&self) -> Vec<Sample> {
        let groups = self.groups.lock().expect("queues poisoned");
        let mut samples = Vec::new();

        for ((app, release, group), tally) in groups.iter() {
            if app.is_empty() {
                continue;
            }

            let labels = [
                ("app".to_owned(), app.clone()),
                ("release".to_owned(), release.clone()),
                ("group".to_owned(), group.clone()),
            ];
            tally.samples(&labels, &mut samples);
        }

        samples
    }
}

/// Where the pool of a group counts what it does (section 11.1); nowhere
/// for a pool that is no named group's.
#[derive(Debug, Clone, Default)]
pub struct GroupTallies {
    /// The connections it opens to its workers.
    pub connects: Option<Arc<ConnectTally>>,
    /// The waits for a slot of them.
    pub queue: Option<Arc<QueueTally>>,
    /// How many requests may wait for one (issue 1509).
    pub rooms: crate::queue::Rooms,
}

impl GroupTallies {
    /// Those of a group, which live as long as the edge.
    pub fn of(app: &str, release: &str, group: &str) -> Self {
        Self {
            connects: Some(CONNECTS.tally(app, release, group)),
            queue: Some(QUEUES.tally(app, release, group)),
            rooms: crate::queue::Rooms::of(app, release, group),
        }
    }
}

/// `muru_request_oldest_seconds` for each group of the routing, and for
/// each other that has a request in flight, as a release does that no
/// longer takes new ones.
fn oldest_samples(log: &AccessLog, routing: &Routing) -> Vec<Sample> {
    let mut oldest = log.oldest();

    for pools in routing.app_pools() {
        let (app, release) = pools.labels();

        let groups = if pools.server().is_some() {
            vec![crate::upstream::GROUP.to_owned()]
        } else {
            pools.pools().into_iter().map(|(group, _)| group).collect()
        };

        for group in groups {
            oldest
                .entry((app.to_owned(), release.to_owned(), group))
                .or_default();
        }
    }

    oldest
        .iter()
        .flat_map(|((app, release, group), oldest)| {
            [("queued", oldest.queued), ("running", oldest.running)].map(|(state, age)| {
                Sample::new(
                    "muru_request_oldest_seconds",
                    &[
                        ("app", app.as_str()),
                        ("release", release.as_str()),
                        ("group", group.as_str()),
                        ("state", state),
                    ],
                    age.as_secs_f64(),
                )
            })
        })
        .collect()
}

/// How many seconds of samples `muru_capacity_utilization` averages.
const UTILIZATION_WINDOW: usize = 30;

/// Section 11.1: each group's busy slots over its slots, sampled every
/// second and averaged over the last `UTILIZATION_WINDOW`, a saturation
/// signal for an autoscaler that the moment of a scrape cannot give: an
/// I/O-bound application waiting on its database shows little CPU while
/// its slots are full. A group whose workers have threads and an event
/// loop is sampled on each side and reported as its busier side, the
/// one that runs out first. One edge runs in a process, so one record
/// serves.
pub static UTILIZATION: Utilization = Utilization {
    windows: Mutex::new(BTreeMap::new()),
};

/// The recent busy and total slots of each group, on its threads and on
/// its event loop.
pub struct Utilization {
    windows: Mutex<BTreeMap<GroupKey, Vec<Sides>>>,
}

/// One second's sample of a group: the slots and the busy slots of its
/// workers' threads, then of their event loops.
type Sides = [(usize, usize); 2];

/// A group by its application, release and name.
type GroupKey = (String, String, String);

impl Utilization {
    /// Take one second's sample of every group the routing has, and
    /// forget the groups it no longer has.
    pub fn sample(&self, routing: &Routing) {
        let mut windows = self.windows.lock().expect("utilization poisoned");
        let mut seen = BTreeMap::new();

        for pools in routing.app_pools() {
            if pools.server().is_some() {
                continue;
            }

            let (app, release) = pools.labels();

            for (group, pool) in pools.pools() {
                let workers = pool.workers();
                let threads = (
                    workers.iter().map(|worker| worker.threads).sum(),
                    workers.iter().map(|worker| worker.threads_busy).sum(),
                );
                let event_loop = (
                    workers.iter().map(|worker| worker.loop_slots).sum(),
                    workers.iter().map(|worker| worker.loop_busy).sum(),
                );
                let key = (app.to_owned(), release.to_owned(), group.clone());
                let mut window = windows.remove(&key).unwrap_or_default();

                if window.len() == UTILIZATION_WINDOW {
                    window.remove(0);
                }

                window.push([threads, event_loop]);
                seen.insert(key, window);
            }
        }

        *windows = seen;
    }

    /// `muru_capacity_utilization` for every group sampled.
    pub fn samples(&self) -> Vec<Sample> {
        let windows = self.windows.lock().expect("utilization poisoned");

        windows
            .iter()
            .map(|((app, release, group), window)| {
                let (slots, busy) = crate::link::busier((0..2).map(|side| {
                    (
                        window.iter().map(|sample| sample[side].0).sum::<usize>(),
                        window.iter().map(|sample| sample[side].1).sum::<usize>(),
                    )
                }));

                let ratio = if slots == 0 {
                    0.0
                } else {
                    busy as f64 / slots as f64
                };

                Sample::new(
                    "muru_capacity_utilization",
                    &[
                        ("app", app.as_str()),
                        ("release", release.as_str()),
                        ("group", group.as_str()),
                    ],
                    ratio,
                )
            })
            .collect()
    }
}

/// Gauges from the worker pools of the routing tables in force: slots
/// and queue depth per group, and the snapshot version.
pub fn pool_samples(routing: &Routing) -> Vec<Sample> {
    let mut samples = UTILIZATION.samples();
    samples.extend(crate::health::HEALTH.samples());
    samples.extend(CONNECTS.samples());
    samples.extend(QUEUES.samples());

    // Issue 1509: how many requests may wait, where a limit is set.

    let mut limits = Vec::new();
    let mut limited: Vec<String> = Vec::new();
    let mut limit =
        |of: crate::queue::Limit, labels: &[(&str, &str)], room: &crate::queue::Room| {
            if room.limit() > 0 {
                let mut labels = labels.to_vec();
                labels.push(("limit", of.name()));
                limits.push(Sample::new(
                    "muru_queue_limit",
                    &labels,
                    room.limit() as f64,
                ));
            }
        };
    limit(crate::queue::Limit::Edge, &[], &crate::queue::edge());

    for pools in routing.app_pools() {
        let (app, release) = pools.labels();

        // A managed HTTP release (section 9.9) has instances, reported
        // by their health below, and no slots.

        if pools.server().is_some() {
            continue;
        }

        if !limited.iter().any(|seen| seen == app) {
            limited.push(app.to_owned());
            limit(
                crate::queue::Limit::App,
                &[("app", app)],
                &crate::queue::app_room(app),
            );
        }

        for (group, pool) in pools.pools() {
            let labels = [
                ("app", app),
                ("release", release),
                ("group", group.as_str()),
            ];
            let workers = pool.workers();
            samples.push(Sample::new(
                "muru_queue_depth",
                &labels,
                pool.waiting() as f64,
            ));
            samples.push(Sample::new(
                "muru_queue_behind",
                &labels,
                f64::from(u8::from(pool.shortened().is_some())),
            ));
            limit(
                crate::queue::Limit::Group,
                &labels,
                &crate::queue::group_room(app, release, &group),
            );

            // Section 5.1: a request is held against the side that runs
            // it, so a group has a series for each side its workers have,
            // the threads first.

            let mut sides = [
                (crate::link::SIDE_THREADS, 0, 0),
                (crate::link::SIDE_LOOP, 0, 0),
            ];

            for (side, slots, busy) in workers.iter().flat_map(|worker| worker.sides()) {
                let entry = sides
                    .iter_mut()
                    .find(|(name, _, _)| *name == side)
                    .expect("a side is the threads or the loop");
                entry.1 += slots;
                entry.2 += busy;
            }

            // Section 13.10: each worker's slots, named by its place in
            // the pool, as the access record names it, and by its socket,
            // as its host does.

            for worker in &workers {
                let index = worker.index.to_string();
                let socket = worker.path.display().to_string();
                let labels = [
                    ("app", app),
                    ("release", release),
                    ("group", group.as_str()),
                    ("worker", index.as_str()),
                    ("socket", socket.as_str()),
                ];
                samples.push(Sample::new(
                    LIVE_WORKER_BUSY,
                    &labels,
                    worker.in_flight as f64,
                ));
                samples.push(Sample::new(LIVE_WORKER_SLOTS, &labels, worker.slots as f64));
            }

            for (side, slots, busy) in sides {
                if slots == 0 {
                    continue;
                }

                let labels = [
                    ("app", app),
                    ("release", release),
                    ("group", group.as_str()),
                    ("side", side),
                ];
                samples.push(Sample::new("muru_slots_busy", &labels, busy as f64));
                samples.push(Sample::new("muru_slots_total", &labels, slots as f64));

                // Issue 1364: the connections that stay open take slots
                // and may do no work, so they are sampled apart for what
                // reads the slots as load.

                if side == crate::link::SIDE_LOOP {
                    let open: usize = workers.iter().map(|worker| worker.loop_open).sum();
                    samples.push(Sample::new("muru_slots_held_open", &labels, open as f64));
                }
            }
        }
    }

    samples.extend(limits);

    for upstream in routing.upstreams() {
        samples.extend(upstream.samples());
    }

    for server in routing.servers() {
        samples.extend(server.samples());
    }

    samples.push(Sample::new(
        "muru_snapshot_version",
        &[],
        routing.version() as f64,
    ));
    samples
}

/// The edge's whole sample set (issue 1325): the requests it completed,
/// the worker pools of the routing in force, and its listeners'
/// connections with what the upload spool holds. The edge process, a
/// run's metrics, its one-second loop and its dashboard's history all
/// take the set from here, so none of them leaves a part out.
pub fn edge_samples(
    log: &AccessLog,
    routing: &Routing,
    connections: &crate::ConnectionCounts,
) -> Vec<Sample> {
    let mut samples = log.metrics().samples();
    samples.extend(pool_samples(routing));
    samples.extend(oldest_samples(log, routing));
    samples.extend(connections.samples());
    samples
}

/// The family a sample is of; none for a sample of no family, which is
/// never written.
pub fn family_of(sample: &Sample) -> Option<&'static Family> {
    FAMILIES.iter().find(|family| belongs(sample, family))
}

/// The samples `mode` exports (issue 1325): every one but those of a
/// family whose modes it is not among.
pub fn exported(mode: Mode, samples: impl IntoIterator<Item = Sample>) -> Vec<Sample> {
    samples
        .into_iter()
        .filter(|sample| family_of(sample).is_none_or(|family| family.modes.has(mode)))
        .collect()
}

/// Fold samples from several sources into one set: counters and gauges
/// with the same name and labels are summed, and of the snapshot version,
/// the age of the oldest request and how many may wait it is the highest
/// reported.
pub fn aggregate(samples: impl IntoIterator<Item = Sample>) -> Vec<Sample> {
    let mut folded: Vec<Sample> = Vec::new();

    for sample in samples {
        match folded
            .iter_mut()
            .find(|seen| seen.name == sample.name && seen.labels == sample.labels)
        {
            Some(seen)
                if matches!(
                    sample.name.as_str(),
                    "muru_snapshot_version"
                        | "muru_request_oldest_seconds"
                        | "muru_queue_limit"
                        | "muru_queue_behind"
                ) =>
            {
                seen.value = seen.value.max(sample.value);
            }
            Some(seen) => seen.value += sample.value,
            None => folded.push(sample),
        }
    }

    folded
}

/// The samples in the Prometheus text format, family by family in the
/// order of `FAMILIES`, with HELP and TYPE lines, sorted within a family
/// by labels with the buckets in order. Labels with empty values are
/// left out. Samples of no known family are not written.
pub fn render(samples: &[Sample]) -> String {
    let mut text = String::new();

    for family in FAMILIES {
        let mut members: Vec<&Sample> = samples
            .iter()
            .filter(|sample| belongs(sample, family))
            .collect();

        if members.is_empty() {
            continue;
        }

        members.sort_by(|left, right| order(left, right));
        let _ = writeln!(text, "# HELP {} {}", family.name, family.help);
        let _ = writeln!(text, "# TYPE {} {}", family.name, kind_name(family.kind));

        for sample in members {
            text.push_str(&sample.name);
            let labels: Vec<String> = sample
                .labels
                .iter()
                .filter(|(_, value)| !value.is_empty())
                .map(|(name, value)| format!("{name}=\"{}\"", escape(value)))
                .collect();

            if !labels.is_empty() {
                let _ = write!(text, "{{{}}}", labels.join(","));
            }

            let _ = writeln!(text, " {}", number(sample.value));
        }
    }

    text
}

fn belongs(sample: &Sample, family: &Family) -> bool {
    match family.kind {
        Kind::Histogram => sample
            .name
            .strip_prefix(family.name)
            .is_some_and(|suffix| matches!(suffix, "_bucket" | "_sum" | "_count")),
        Kind::Counter | Kind::Gauge => sample.name == family.name,
    }
}

/// Samples by name then labels, with `le` compared as a number so the
/// buckets stay in bound order.
fn order(left: &Sample, right: &Sample) -> std::cmp::Ordering {
    left.name.cmp(&right.name).then_with(|| {
        for ((left_name, left_value), (right_name, right_value)) in
            left.labels.iter().zip(&right.labels)
        {
            let ordering = left_name.cmp(right_name).then_with(|| {
                if left_name == "le" {
                    bound(left_value).total_cmp(&bound(right_value))
                } else {
                    left_value.cmp(right_value)
                }
            });

            if ordering.is_ne() {
                return ordering;
            }
        }

        left.labels.len().cmp(&right.labels.len())
    })
}

fn bound(le: &str) -> f64 {
    if le == "+Inf" {
        f64::INFINITY
    } else {
        le.parse().unwrap_or(f64::INFINITY)
    }
}

fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Counter => "counter",
        Kind::Gauge => "gauge",
        Kind::Histogram => "histogram",
    }
}

fn escape(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

/// A value as the text format writes it: whole numbers without a
/// fraction, others as the shortest representation.
fn number(value: f64) -> String {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;
    use std::time::SystemTime;

    use super::*;

    #[test]
    fn every_family_is_in_the_metrics_guide_and_nothing_else_is() {
        // The table of the how-to names each family once, in a backticked
        // first column; the two lists must agree or the guide has drifted.

        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/howto/metrics.md");
        let guide = std::fs::read_to_string(path).expect("the metrics how-to is readable");
        let documented: std::collections::BTreeSet<&str> = guide
            .lines()
            .filter_map(|line| line.strip_prefix("| `muru_"))
            .filter_map(|rest| rest.split_once('`'))
            .map(|(name, _)| name)
            .collect();
        let exported: std::collections::BTreeSet<&str> = FAMILIES
            .iter()
            .map(|family| family.name.trim_start_matches("muru_"))
            .collect();

        let undocumented: Vec<&&str> = exported.difference(&documented).collect();
        let unexported: Vec<&&str> = documented.difference(&exported).collect();
        assert!(
            undocumented.is_empty(),
            "not in the guide: {undocumented:?}"
        );
        assert!(unexported.is_empty(), "in the guide only: {unexported:?}");
    }

    #[test]
    fn the_guide_says_which_modes_export_a_family_as_the_table_of_families_does() {
        // Issue 1325: a row ends with the note of its family's modes,
        // and a family every mode exports has neither note.

        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/howto/metrics.md");
        let guide = std::fs::read_to_string(path).expect("the metrics how-to is readable");
        let notes = [Modes::DaemonAndServe, Modes::Daemon, Modes::Run].map(Modes::note);

        for family in FAMILIES {
            let start = format!("| `{}` |", family.name);
            let row = guide
                .lines()
                .find(|line| line.starts_with(&start))
                .unwrap_or_else(|| panic!("{} has no row", family.name));
            let said = notes
                .iter()
                .find(|note| row.ends_with(&format!("{note} |")))
                .copied()
                .unwrap_or("");

            assert_eq!(
                said,
                family.modes.note(),
                "the row of {} says {said:?}",
                family.name
            );
        }
    }

    #[test]
    fn a_mode_exports_no_family_its_mode_is_not_among() {
        let samples = || {
            vec![
                Sample::new("muru_requests_total", &[], 1.0),
                Sample::new("muru_cgroup_cpu_quota", &[], 2.0),
                Sample::new("muru_server_exits_total", &[], 3.0),
                Sample::new(LIVE_WORKER_BUSY, &[], 4.0),
                Sample::new(crate::tunnel::GATE, &[], 5.0),
            ]
        };
        let names = |mode| -> Vec<String> {
            exported(mode, samples())
                .into_iter()
                .map(|sample| sample.name)
                .collect()
        };

        assert_eq!(names(Mode::Daemon).len(), 4);
        assert!(!names(Mode::Daemon).contains(&crate::tunnel::GATE.to_owned()));
        assert_eq!(
            names(Mode::Serve),
            [
                "muru_requests_total",
                "muru_cgroup_cpu_quota",
                LIVE_WORKER_BUSY
            ]
        );
        assert_eq!(
            names(Mode::Run),
            ["muru_requests_total", LIVE_WORKER_BUSY, crate::tunnel::GATE]
        );
    }

    #[test]
    fn the_tunnel_s_requests_are_counted_by_status_class_in_a_family_of_their_own() {
        // Issue 1322: the listener named tunnel marks them, and a run
        // without a tunnel has no series of the family.

        let metrics = Metrics::default();
        metrics.observe(&record(200, "", Some(0), 4));
        assert!(!render(&metrics.samples()).contains("muru_tunnel_requests_total"));

        let through = |status: u16, reason: &str| Record {
            listener: crate::tunnel::LISTENER.to_owned(),
            ..record(status, reason, None, 0)
        };
        metrics.observe(&through(200, ""));
        metrics.observe(&through(204, ""));
        metrics.observe(&through(403, crate::tunnel::PRIVATE));

        // Issue 481: a daemon's tunnel listener has a name of its own,
        // and the family says which listener and which application.

        metrics.observe(&Record {
            listener: "office".to_owned(),
            app: "blog".to_owned(),
            ..record(200, "", Some(0), 4)
        });
        let text = render(&metrics.samples());

        assert!(
            text.contains(
                "muru_tunnel_requests_total{app=\"blog\",listener=\"office\",status=\"2xx\"} 1\n"
            ),
            "{text}"
        );

        assert!(
            text.contains(
                "muru_tunnel_requests_total{app=\"shop\",listener=\"tunnel\",status=\"2xx\"} 2\n"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "muru_tunnel_requests_total{app=\"shop\",listener=\"tunnel\",status=\"4xx\"} 1\n"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "muru_request_bytes_total{app=\"shop\",release=\"r1\",listener=\"tunnel\"}"
            ),
            "{text}"
        );
    }

    #[test]
    fn a_signal_histogram_is_rendered_from_cumulative_counts() {
        // Three observations: one within 0.1 ms, one within 5 ms and one
        // beyond every bound, summing to 60.00305 s.

        let counts = [1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3];
        let labels = [("app", "shop"), ("worker", "0")];
        let samples = signal_histogram("muru_gil_wait_seconds", &labels, &counts, 60_003_050);
        let text = render(&samples);

        assert!(
            text.contains("# TYPE muru_gil_wait_seconds histogram\n"),
            "{text}"
        );
        assert!(
            text.contains(
                "muru_gil_wait_seconds_bucket{app=\"shop\",worker=\"0\",le=\"0.0001\"} 1\n"
            ),
            "{text}"
        );
        assert!(
            text.contains("muru_gil_wait_seconds_bucket{app=\"shop\",worker=\"0\",le=\"5\"} 2\n"),
            "{text}"
        );
        assert!(
            text.contains(
                "muru_gil_wait_seconds_bucket{app=\"shop\",worker=\"0\",le=\"+Inf\"} 3\n"
            ),
            "{text}"
        );
        assert!(
            text.contains("muru_gil_wait_seconds_sum{app=\"shop\",worker=\"0\"} 60.00305\n"),
            "{text}"
        );
        assert!(
            text.contains("muru_gil_wait_seconds_count{app=\"shop\",worker=\"0\"} 3\n"),
            "{text}"
        );

        assert!(text.contains("le=\"0.0025\"} 1\n"), "{text}");
        assert!(text.contains("le=\"0.005\"} 2\n"), "{text}");

        // A worker on an earlier runtime library counts over fewer
        // bounds, which are the ones named, and none it did not count.

        let earlier = [1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 3];
        let samples = signal_histogram("muru_gil_wait_seconds", &labels, &earlier, 60_003_050);
        let text = render(&samples);
        assert!(text.contains("le=\"0.005\"} 2\n"), "{text}");
        assert!(text.contains("le=\"+Inf\"} 3\n"), "{text}");
        assert!(!text.contains("le=\"0.0025\""), "{text}");

        // Nothing observed, or counts of another shape, give nothing.

        assert!(signal_histogram("muru_loop_lag_seconds", &labels, &[0; 16], 0).is_empty());
        assert!(signal_histogram("muru_loop_lag_seconds", &labels, &[1, 2], 7).is_empty());
    }

    fn record(status: u16, reason: &str, worker: Option<usize>, total_ms: u64) -> Record {
        Record {
            started: SystemTime::now(),
            request_id: "01".to_owned(),
            client: IpAddr::from([127, 0, 0, 1]),
            app: "shop".to_owned(),
            release: "r1".to_owned(),
            host: "shop.example.com".to_owned(),
            virtual_host: "shop".to_owned(),
            names: None,
            referer: None,
            user_agent: None,
            group: "default".to_owned(),
            mount: "default".to_owned(),
            route: "/".into(),
            snapshot: 3,
            method: "GET".to_owned(),
            target: "/".to_owned(),
            app_path: None,
            version: "HTTP/1.1".to_owned(),
            listener: "127.0.0.1:8080".to_owned(),
            status,
            reason: reason.to_owned(),
            bytes: 10,
            received: 0,
            worker,
            worker_pid: None,
            upstream: false,
            thread: None,
            retried: false,
            queue: Duration::from_millis(1),
            application: Duration::from_millis(total_ms / 2),
            total: Duration::from_millis(total_ms),
            phases: Default::default(),
            waits: Default::default(),
            cpu: None,
            client_times: Default::default(),
            redirects: Vec::new(),
            rewrites: Vec::new(),
            client_class: "default".to_owned(),
            websocket: None,
            handoff: None,
            connection: String::new(),
            connection_requests: 1,
        }
    }

    #[test]
    fn a_requests_phases_are_observed_in_buckets_from_a_microsecond() {
        let metrics = Metrics::default();
        let mut served = record(200, "", Some(0), 60);
        served.phases = Phases {
            edge: Some(Duration::from_micros(8)),
            connect: None,
            transit: Some(Duration::from_micros(20)),
            pickup: Some(Duration::from_micros(40)),
            gil: Some(Duration::ZERO),
            prepare: Some(Duration::from_micros(15)),
            event_loop: None,
            handler: Some(Duration::from_millis(50)),
            returning: Some(Duration::from_micros(30)),
            body: Some(Duration::from_micros(200)),
        };
        served.queue = Duration::from_millis(2);
        metrics.observe(&served);

        // A response the edge made has no phases, and adds no series.

        metrics.observe(&record(404, "not_found", None, 1));

        let text = render(&metrics.samples());
        let labels = "app=\"shop\",release=\"r1\",group=\"default\"";

        assert!(
            text.contains("# TYPE muru_request_phase_seconds histogram\n"),
            "{text}"
        );

        for (phase, le, count) in [
            ("edge", "0.000005", 0),
            ("edge", "0.00001", 1),
            ("gil", "0.000001", 1),
            ("queue", "0.000001", 0),
            ("queue", "0.0025", 1),
            ("transit", "0.00001", 0),
            ("transit", "0.000025", 1),
            ("pickup", "0.00005", 1),
            ("handler", "0.025", 0),
            ("handler", "0.05", 1),
            ("return", "0.00005", 1),
            ("body", "0.00025", 1),
        ] {
            let line = format!(
                "muru_request_phase_seconds_bucket{{{labels},phase=\"{phase}\",le=\"{le}\"}} {count}\n"
            );
            assert!(text.contains(&line), "{line} not in {text}");
        }

        // A WSGI request has no wait for an event loop: no series.

        assert!(!text.contains("phase=\"loop\""), "{text}");
        assert!(
            text.contains(&format!(
                "muru_request_phase_seconds_count{{{labels},phase=\"handler\"}} 1\n"
            )),
            "{text}"
        );

        // The wait for a worker is a phase of this family as well, for
        // the request a worker served alone.

        assert!(
            text.contains(&format!(
                "muru_request_phase_seconds_count{{{labels},phase=\"queue\"}} 1\n"
            )),
            "{text}"
        );

        // The three phases of the older family are as they were.

        assert!(
            text.contains(&format!(
                "muru_request_duration_seconds_bucket{{{labels},phase=\"queue\",le=\"0.0025\"}} 1\n"
            )),
            "{text}"
        );
        assert!(
            !text.contains("muru_request_duration_seconds_bucket{app=\"shop\",release=\"r1\",group=\"default\",phase=\"queue\",le=\"0.000001\"}"),
            "{text}"
        );

        assert!(
            text.contains(&format!(
                "muru_request_duration_seconds_count{{{labels},phase=\"total\"}} 2\n"
            )),
            "{text}"
        );
    }

    #[test]
    fn the_connections_opened_to_a_groups_workers_are_counted_by_outcome_and_timed() {
        let connects = Connects {
            groups: Mutex::new(BTreeMap::new()),
        };
        let api = connects.tally("shop", "r1", "api");

        // A group that has opened none has no series.

        assert_eq!(connects.samples(), []);

        api.count(ConnectOutcome::Ok, Duration::from_micros(80));
        api.count(ConnectOutcome::Ok, Duration::from_micros(300));
        api.count(ConnectOutcome::Timeout, Duration::from_secs(5));

        // The same tally is given for the group again, so a pool made
        // again goes on counting where the last left off.

        connects
            .tally("shop", "r1", "api")
            .count(ConnectOutcome::Refused, Duration::from_micros(40));

        let text = render(&connects.samples());
        let labels = r#"app="shop",release="r1",group="api""#;

        assert!(
            text.contains(&format!(
                "muru_link_connects_total{{{labels},outcome=\"ok\"}} 2\n"
            )),
            "{text}"
        );
        assert!(
            text.contains(&format!(
                "muru_link_connects_total{{{labels},outcome=\"refused\"}} 1\n"
            )),
            "{text}"
        );
        assert!(
            text.contains(&format!(
                "muru_link_connects_total{{{labels},outcome=\"timeout\"}} 1\n"
            )),
            "{text}"
        );
        assert!(!text.contains("outcome=\"error\""), "{text}");

        // Only those that connected are timed, in the fine buckets.

        assert!(
            text.contains(&format!(
                "muru_link_connect_seconds_bucket{{{labels},le=\"0.0001\"}} 1\n"
            )),
            "{text}"
        );
        assert!(
            text.contains(&format!("muru_link_connect_seconds_count{{{labels}}} 2\n")),
            "{text}"
        );
    }

    #[test]
    fn what_a_request_waited_for_is_observed_where_its_worker_said() {
        let metrics = Metrics::default();
        let mut waited = record(200, "", Some(0), 20);
        waited.waits = Waits {
            gil_wait: Some(Duration::from_millis(3)),
            gil_waits: Some(2),
            gc_pause: Some(Duration::ZERO),
            loop_held: None,
        };
        metrics.observe(&waited);
        metrics.observe(&record(200, "", Some(0), 20));

        let text = render(&metrics.samples());
        let labels = "app=\"shop\",release=\"r1\",group=\"default\"";

        for line in [
            format!("muru_request_gil_wait_seconds_bucket{{{labels},le=\"0.0025\"}} 0\n"),
            format!("muru_request_gil_wait_seconds_bucket{{{labels},le=\"0.005\"}} 1\n"),
            format!("muru_request_gil_wait_seconds_count{{{labels}}} 1\n"),
            format!("muru_request_gc_pause_seconds_bucket{{{labels},le=\"0.00001\"}} 1\n"),
        ] {
            assert!(text.contains(&line), "{line} not in {text}");
        }

        // No request of the group waited for an event loop.

        assert!(!text.contains("muru_request_loop_held_seconds_"), "{text}");
    }

    /// Issue 1455: a request of minutes is told from one of 12 seconds, and
    /// its handler's phase agrees with its duration.
    #[test]
    fn a_request_of_more_than_ten_seconds_has_a_bucket_of_its_own() {
        let metrics = Metrics::default();
        let mut slow = record(200, "", Some(0), 45_000);
        slow.phases.handler = Some(Duration::from_secs(45));
        metrics.observe(&slow);

        let text = render(&metrics.samples());
        let labels = "app=\"shop\",release=\"r1\",group=\"default\"";

        for (family, phase) in [
            ("muru_request_duration_seconds", "total"),
            ("muru_request_phase_seconds", "handler"),
        ] {
            for (le, count) in [("10", 0), ("30", 0), ("60", 1), ("300", 1)] {
                let line =
                    format!("{family}_bucket{{{labels},phase=\"{phase}\",le=\"{le}\"}} {count}\n");
                assert!(text.contains(&line), "{line} not in {text}");
            }
        }

        // The two sets above 10 seconds are the same.

        assert_eq!(PHASE_BUCKETS[8..], BUCKETS);
    }

    /// Issue 1454: the total grows while requests wait, by as many
    /// seconds a second as there are of them.
    #[test]
    fn the_time_waited_adds_up_over_the_requests_as_it_passes() {
        let start = Instant::now();
        let at = |seconds: u64| start + Duration::from_secs(seconds);
        let mut queue = Queue::default();
        assert_eq!(queue.by(at(5)), Duration::ZERO);

        // One waits from 10 s to 14 s, and another from 12 s to 20 s.

        queue.change(at(10), 1);
        assert_eq!(queue.by(at(11)), Duration::from_secs(1));
        queue.change(at(12), 2);
        assert_eq!(queue.by(at(13)), Duration::from_secs(4));
        queue.change(at(14), 1);
        queue.change(at(20), 0);
        assert_eq!(queue.by(at(100)), Duration::from_secs(12));
    }

    #[test]
    fn a_wait_is_counted_for_its_side_until_it_is_dropped() {
        let tally = Arc::new(QueueTally::default());
        assert_eq!(tally.only_side(), "");
        tally.has("threads");
        assert_eq!(tally.only_side(), "threads");

        let first = tally.wait("loop");
        let second = tally.wait("loop");
        assert_eq!(tally.sides()["loop"].waiting, 2);
        drop(first);
        assert_eq!(tally.sides()["loop"].waiting, 1);
        drop(second);
        assert_eq!(tally.sides()["loop"].waiting, 0);
        assert_eq!(tally.sides()["threads"].waiting, 0);

        // With two sides there is no saying which a group with no workers
        // is to run a request on.

        assert_eq!(tally.only_side(), "");
        let mut samples = Vec::new();
        tally.samples(&[], &mut samples);
        assert_eq!(samples.len(), 6);
        assert_eq!(samples[1].value, 0.0);

        // Those that were not let wait are counted by the limit that
        // refused them.

        tally.refuse(crate::queue::Limit::App);
        samples.clear();
        tally.samples(&[], &mut samples);
        let refused: Vec<(String, f64)> = samples[2..]
            .iter()
            .map(|sample| (sample.labels[0].1.clone(), sample.value))
            .collect();
        assert_eq!(
            refused,
            [
                ("wait".to_owned(), 0.0),
                ("group".to_owned(), 0.0),
                ("app".to_owned(), 1.0),
                ("edge".to_owned(), 0.0)
            ]
        );
    }

    #[test]
    fn the_oldest_request_is_the_highest_reported_and_not_the_sum() {
        let oldest = |seconds| {
            Sample::new(
                "muru_request_oldest_seconds",
                &[("state", "running")],
                seconds,
            )
        };
        let folded = aggregate([oldest(3.0), oldest(8.0), oldest(1.0)]);
        assert_eq!(folded, [oldest(8.0)]);
    }

    /// Issue 1453: only a request that was on an application thread has a
    /// CPU time, and a group with none of them no series.
    #[test]
    fn the_cpu_time_of_a_request_is_observed_where_it_has_one() {
        let metrics = Metrics::default();
        metrics.observe(&record(200, "", Some(0), 20));
        assert!(!render(&metrics.samples()).contains("muru_request_cpu_seconds_"));

        let mut used = record(200, "", Some(0), 20);
        used.cpu = Some(Duration::from_millis(3));
        metrics.observe(&used);

        let text = render(&metrics.samples());
        let labels = "app=\"shop\",release=\"r1\",group=\"default\"";

        for line in [
            format!("muru_request_cpu_seconds_bucket{{{labels},le=\"0.0025\"}} 0\n"),
            format!("muru_request_cpu_seconds_bucket{{{labels},le=\"0.005\"}} 1\n"),
            format!("muru_request_cpu_seconds_count{{{labels}}} 1\n"),
        ] {
            assert!(text.contains(&line), "{line} not in {text}");
        }
    }

    /// What a request waited in all: for a worker, for a thread, and
    /// for the GIL and the event loop as its worker totaled them where
    /// it said, the phases of those names otherwise. A request that
    /// waited for nothing is observed as zero, and one the edge
    /// answered is not observed.
    #[test]
    fn what_a_request_waited_in_all_is_observed_for_each_a_worker_served() {
        let metrics = Metrics::default();
        let mut waited = record(200, "", Some(0), 60);
        waited.queue = Duration::from_millis(2);
        waited.phases.pickup = Some(Duration::from_micros(500));
        waited.phases.gil = Some(Duration::from_millis(1));
        waited.phases.event_loop = Some(Duration::from_millis(4));
        waited.waits.gil_wait = Some(Duration::from_millis(3));
        assert_eq!(waited.waited(), Duration::from_micros(9_500));
        metrics.observe(&waited);

        let mut quick = record(200, "", Some(0), 1);
        quick.queue = Duration::ZERO;
        assert_eq!(quick.waited(), Duration::ZERO);
        metrics.observe(&quick);
        metrics.observe(&record(404, "not_found", None, 1));

        let text = render(&metrics.samples());
        let labels = "app=\"shop\",release=\"r1\",group=\"default\"";

        for line in [
            "# TYPE muru_request_wait_seconds histogram\n".to_owned(),
            format!("muru_request_wait_seconds_bucket{{{labels},le=\"0.000001\"}} 1\n"),
            format!("muru_request_wait_seconds_bucket{{{labels},le=\"0.005\"}} 1\n"),
            format!("muru_request_wait_seconds_bucket{{{labels},le=\"0.01\"}} 2\n"),
            format!("muru_request_wait_seconds_count{{{labels}}} 2\n"),
            format!("muru_request_wait_seconds_sum{{{labels}}} 0.0095\n"),
        ] {
            assert!(text.contains(&line), "{line} not in {text}");
        }
    }

    /// Issue 1293: the time a request took to arrive and the time its
    /// client held the response back, each observed where it was
    /// measured.
    #[test]
    fn the_stretches_that_were_the_clients_are_observed_where_measured() {
        let metrics = Metrics::default();
        let mut slow = record(200, "", Some(0), 20);
        slow.client_times = ClientTimes {
            read: Some(Duration::from_millis(210)),
            send_blocked: None,
        };
        metrics.observe(&slow);
        metrics.observe(&record(200, "", Some(0), 20));

        let text = render(&metrics.samples());
        let labels = "app=\"shop\",release=\"r1\",group=\"default\"";

        for line in [
            format!("muru_request_read_seconds_bucket{{{labels},le=\"0.1\"}} 0\n"),
            format!("muru_request_read_seconds_bucket{{{labels},le=\"0.25\"}} 1\n"),
            format!("muru_request_read_seconds_count{{{labels}}} 1\n"),
        ] {
            assert!(text.contains(&line), "{line} not in {text}");
        }

        // No response of the group went out in more than one piece.

        assert!(
            !text.contains("muru_response_send_blocked_seconds_"),
            "{text}"
        );

        slow.client_times.send_blocked = Some(Duration::from_secs(3));
        metrics.observe(&slow);
        let text = render(&metrics.samples());
        let line = format!("muru_response_send_blocked_seconds_bucket{{{labels},le=\"5\"}} 1\n");
        assert!(text.contains(&line), "{line} not in {text}");
    }

    #[test]
    fn requests_are_counted_by_status_class_and_reason() {
        let metrics = Metrics::default();
        metrics.observe(&record(200, "", Some(0), 4));
        metrics.observe(&record(204, "", Some(1), 4));
        metrics.observe(&record(503, "no_workers", None, 0));
        let text = render(&metrics.samples());
        assert!(
            text.contains(
                "muru_requests_total{app=\"shop\",release=\"r1\",group=\"default\",mount=\"default\",status=\"2xx\",client_class=\"default\"} 2\n"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "muru_requests_total{app=\"shop\",release=\"r1\",group=\"default\",mount=\"default\",status=\"5xx\",reason=\"no_workers\",client_class=\"default\"} 1\n"
            ),
            "{text}"
        );
        assert!(text.starts_with("# HELP muru_requests_total "), "{text}");
        assert!(
            text.contains("# TYPE muru_requests_total counter\n"),
            "{text}"
        );
    }

    #[test]
    fn bytes_are_counted_by_application_release_and_listener() {
        let metrics = Metrics::default();
        let posted = Record {
            received: 300,
            ..record(200, "", Some(0), 4)
        };
        metrics.observe(&posted);
        metrics.observe(&record(200, "", Some(1), 4));
        metrics.count_websocket_bytes(&record(101, "", Some(0), 0), 7, 5);
        let text = render(&metrics.samples());
        let labels = "{app=\"shop\",release=\"r1\",listener=\"127.0.0.1:8080\"}";
        assert!(
            text.contains(&format!("muru_request_bytes_total{labels} 307\n")),
            "{text}"
        );
        assert!(
            text.contains(&format!("muru_response_bytes_total{labels} 25\n")),
            "{text}"
        );
    }

    #[test]
    fn histograms_are_cumulative_and_skip_edge_generated_responses() {
        let metrics = Metrics::default();
        metrics.observe(&record(200, "", Some(0), 4));
        metrics.observe(&record(200, "", Some(0), 300));
        metrics.observe(&record(503, "no_workers", None, 0));
        let text = render(&metrics.samples());
        let line = |phase: &str, le: &str| {
            format!(
                "muru_request_duration_seconds_bucket{{app=\"shop\",release=\"r1\",group=\"default\",phase=\"{phase}\",le=\"{le}\"}}"
            )
        };
        assert!(
            text.contains(&format!("{} 2\n", line("total", "0.005"))),
            "{text}"
        );
        assert!(
            text.contains(&format!("{} 3\n", line("total", "0.5"))),
            "{text}"
        );
        assert!(
            text.contains(&format!("{} 3\n", line("total", "+Inf"))),
            "{text}"
        );

        // A refusal is no part of the time of the requests served.

        assert!(
            text.contains(&format!("{} 1\n", line("served", "0.005"))),
            "{text}"
        );
        assert!(
            text.contains(&format!("{} 2\n", line("served", "+Inf"))),
            "{text}"
        );
        assert!(
            text.contains(&format!("{} 2\n", line("queue", "+Inf"))),
            "{text}"
        );
        assert!(
            text.contains("muru_request_duration_seconds_count{app=\"shop\",release=\"r1\",group=\"default\",phase=\"application\"} 2\n"),
            "{text}"
        );

        // The buckets are written in bound order, not string order.

        let ten = text.find(&line("total", "10")).expect("10");
        let two_and_a_half = text.find(&line("total", "2.5")).expect("2.5");
        let inf = text.find(&line("total", "+Inf")).expect("+Inf");
        assert!(two_and_a_half < ten && ten < inf);
    }

    #[test]
    fn an_observation_of_a_bound_is_within_it_and_one_past_the_last_is_in_none() {
        const BOUNDS: [(f64, &str); 2] = [(0.5, "0.5"), (1.0, "1")];
        let mut histogram = Histogram::with(&BOUNDS);

        for milliseconds in [0, 500, 501, 1000, 1001] {
            histogram.observe(Duration::from_millis(milliseconds));
        }

        let mut samples = Vec::new();
        histogram.samples("seconds", &[], &mut samples);
        let values: Vec<f64> = samples
            .iter()
            .filter(|sample| sample.name == "seconds_bucket")
            .map(|sample| sample.value)
            .collect();
        assert_eq!(values, [2.0, 4.0, 5.0]);
    }

    #[test]
    fn a_request_is_counted_under_its_own_labels_whatever_was_counted_before() {
        // The labels are looked up by the request's own texts, which have
        // to find the key made of copies of them and no other: here they
        // run together the same, and come in no order.

        let metrics = Metrics::default();
        let named = [
            ("b", "a"),
            ("ab", "c"),
            ("a", "bc"),
            ("", "abc"),
            ("abc", ""),
        ];

        for (times, (app, release)) in named.iter().enumerate() {
            for _ in 0..=times {
                let mut served = record(200, "", Some(0), 5);
                served.app = (*app).to_owned();
                served.release = (*release).to_owned();
                metrics.begin(app, release);
                metrics.observe(&served);
            }
        }

        let samples = metrics.samples();

        for name in [
            "muru_requests_total",
            "muru_request_duration_seconds_count",
            "muru_requests_in_flight",
        ] {
            for (times, (app, release)) in named.iter().enumerate() {
                let label = |sample: &Sample, wanted: &str| {
                    sample
                        .labels
                        .iter()
                        .find(|(name, _)| name == wanted)
                        .map(|(_, value)| value.clone())
                        .unwrap_or_default()
                };
                let found: Vec<f64> = samples
                    .iter()
                    .filter(|sample| {
                        sample.name == name
                            && label(sample, "app") == *app
                            && label(sample, "release") == *release
                            && matches!(label(sample, "phase").as_str(), "" | "total")
                    })
                    .map(|sample| sample.value)
                    .collect();
                assert_eq!(found, [(times + 1) as f64], "{name} of {app:?} {release:?}");
            }
        }
    }

    #[test]
    fn in_flight_follows_begin_and_finish() {
        let metrics = Metrics::default();
        metrics.begin("shop", "r1");
        metrics.begin("shop", "r1");
        metrics.finish("shop", "r1");
        let samples = metrics.samples();
        let in_flight = samples
            .iter()
            .find(|sample| sample.name == "muru_requests_in_flight")
            .expect("gauge");
        assert_eq!(in_flight.value, 1.0);
    }

    #[test]
    fn aggregation_sums_matching_samples_and_keeps_the_newest_snapshot() {
        let folded = aggregate([
            Sample::new("muru_slots_total", &[("app", "shop")], 4.0),
            Sample::new("muru_slots_total", &[("app", "shop")], 2.0),
            Sample::new("muru_slots_total", &[("app", "blog")], 1.0),
            Sample::new("muru_snapshot_version", &[], 3.0),
            Sample::new("muru_snapshot_version", &[], 2.0),
        ]);
        assert_eq!(folded.len(), 3);
        assert_eq!(folded[0].value, 6.0);
        assert_eq!(folded[1].value, 1.0);
        assert_eq!(folded[2].value, 3.0);
    }

    #[test]
    fn rendering_escapes_values_and_leaves_empty_labels_out() {
        let text = render(&[
            Sample::new(
                "muru_workers_ready",
                &[("app", "a\"b\\c"), ("group", "")],
                2.0,
            ),
            Sample::new(
                "muru_request_duration_seconds_sum",
                &[("app", "shop")],
                0.0025,
            ),
            Sample::new("not_a_family", &[], 1.0),
        ]);
        assert!(
            text.contains("muru_workers_ready{app=\"a\\\"b\\\\c\"} 2\n"),
            "{text}"
        );
        assert!(
            text.contains("muru_request_duration_seconds_sum{app=\"shop\"} 0.0025\n"),
            "{text}"
        );
        assert!(!text.contains("not_a_family"), "{text}");
    }
}
