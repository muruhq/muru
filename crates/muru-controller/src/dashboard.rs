//! The daemon's dashboard and JSON gateway (design specification section
//! 10.7), served on an internal address from the daemon's own data: each
//! request asks the reconciler for a fresh picture of the node, the
//! charts draw the history the reconciler records every second, and the
//! events stream carries each event as it happens.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use muru_dashboard::{
    DebugAnswer, DebugAsk, DebugSource, EndpointRow, EventRow, EventsSource, History,
    NodeMetricsSource, NodeSource, Reading, Sessions, SocketRow, WebSocketsView, WorkerAnswer,
};
use muru_proto::edge::v1 as pb;
use tokio::net::TcpListener;
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::daemon::Command;
use crate::events::Events;

/// Serve the dashboard on the listener until accepting fails, for the
/// sessions given. It shows and never changes anything.
pub async fn serve(
    listener: TcpListener,
    commands: mpsc::Sender<Command>,
    history: Arc<History>,
    events: Events,
    sessions: Arc<Sessions>,
    info: Arc<crate::daemon::Info>,
) -> anyhow::Result<()> {
    let debug = debug_source(commands.clone());

    // Section 13.10: the Processes section reads what ListProcesses
    // answers.

    let processes_commands = commands.clone();
    let processes: muru_dashboard::ProcessesSource = Arc::new(move || {
        let commands = processes_commands.clone();
        let info = Arc::clone(&info);
        Box::pin(async move {
            let answer = crate::daemon::processes(&commands, &info, Default::default())
                .await
                .ok_or_else(|| "the daemon is stopping".to_owned())?;
            serde_json::to_value(answer).map_err(|error| error.to_string())
        })
    });
    let data_commands = commands.clone();
    let source: NodeSource = Arc::new(move || {
        let commands = data_commands.clone();
        Box::pin(async move {
            let (done_tx, done_rx) = oneshot::channel();
            commands
                .send(Command::Dashboard { done: done_tx })
                .await
                .ok()?;
            done_rx.await.ok()
        })
    });
    let metrics: NodeMetricsSource = Arc::new(move || {
        let commands = commands.clone();
        Box::pin(async move {
            let (done_tx, done_rx) = oneshot::channel();
            commands
                .send(Command::Metrics { done: done_tx })
                .await
                .ok()?;
            done_rx.await.ok()
        })
    });

    // Events arrive as the store records them and go out as rows.

    let (rows, _) = broadcast::channel::<EventRow>(256);
    let mut incoming = events.subscribe();
    let forward = rows.clone();
    tokio::spawn(async move {
        loop {
            match incoming.recv().await {
                Ok(event) => {
                    let _ = forward.send(EventRow {
                        sequence: event.sequence,
                        time: crate::daemon::full_time(event.time_unix_ms),
                        level: event.level.to_owned(),
                        kind: event.kind,
                        subject: event.subject,
                        message: event.message,
                    });
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            }
        }
    });
    let live: EventsSource = Arc::new(move || rows.subscribe());
    muru_dashboard::serve_node(
        listener, source, metrics, history, live, sessions, debug, processes,
    )
    .await
}

/// Section 11.7: ask a release's workers what the inspection pages show,
/// as the admin API's Debug does, with the arguments `muructl debug`
/// sends for the operation and the same wait for the host.
fn debug_source(commands: mpsc::Sender<Command>) -> DebugSource {
    Arc::new(move |ask: DebugAsk| {
        let commands = commands.clone();
        Box::pin(async move {
            let args = if ask.op == "memory" {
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
                .map_or(std::time::Duration::from_secs(20), |seconds| {
                    std::time::Duration::from_secs_f64(seconds) + std::time::Duration::from_secs(15)
                });
            let (done_tx, done_rx) = oneshot::channel();
            commands
                .send(Command::Debug {
                    app: ask.app,
                    id: ask.release.clone(),
                    op: ask.op,
                    worker: ask.worker,
                    args,
                    done: done_tx,
                })
                .await
                .map_err(|_| "the daemon is stopping".to_owned())?;
            let replies = tokio::time::timeout(wait, done_rx)
                .await
                .map_err(|_| format!("the host did not answer in {} seconds", wait.as_secs()))?
                .map_err(|_| "the daemon is stopping".to_owned())??;
            Ok(DebugAnswer {
                release: ask.release,
                workers: replies
                    .into_iter()
                    .map(|reply| WorkerAnswer {
                        index: reply.index,
                        group: reply.group,
                        pid: reply.pid,
                        ok: reply.ok,
                        error: (!reply.error.is_empty()).then_some(reply.error),
                        result: reply
                            .ok
                            .then(|| serde_json::from_str(&reply.result_json).ok())
                            .flatten(),
                    })
                    .collect(),
            })
        })
    })
}

/// The WebSockets an edge reported, as the dashboards show them.
pub fn websockets_view(report: pb::WebSockets) -> WebSocketsView {
    WebSocketsView {
        open: report.open as usize,
        endpoints: report
            .endpoints
            .into_iter()
            .map(|endpoint| EndpointRow {
                app: endpoint.app,
                pattern: endpoint.pattern,
                open: endpoint.open as usize,
            })
            .collect(),
        sockets: report
            .sockets
            .into_iter()
            .map(|socket| SocketRow {
                release: if socket.app.is_empty() {
                    "-".to_owned()
                } else {
                    format!("{}@{}", socket.app, socket.release)
                },
                path: socket.path,
                client: socket.client,
                opened: crate::daemon::full_time(socket.opened_unix_ms),
                age: muru_dashboard::uptime(std::time::Duration::from_millis(
                    crate::model::now_unix_ms().saturating_sub(socket.opened_unix_ms),
                )),
                received: socket.received,
                sent: socket.sent,
                worker: if socket.worker < 0 {
                    "-".to_owned()
                } else {
                    socket.worker.to_string()
                },
                request_id: socket.request_id,
            })
            .collect(),
    }
}

/// A reading of the request counters for the history, from the samples
/// the edge reports: requests and 5xx responses completed, the total
/// time histogram, requests in flight and WebSockets open, and (issue
/// 1296) the sums of the total time and of each phase, the histograms
/// of what requests waited for, the busiest group's utilization and the
/// edge's own loop lag and CPU time.
pub fn reading(samples: &[muru_edge::metrics::Sample], workers: u64) -> Reading {
    type Buckets = std::collections::BTreeMap<u64, (f64, f64)>;

    let mut reading = Reading {
        workers,
        ..Reading::default()
    };
    let mut buckets = Buckets::new();
    let mut gil_wait = Buckets::new();
    let mut loop_held = Buckets::new();
    let mut gc_pause = Buckets::new();
    let mut edge_lag = Buckets::new();
    let label = |sample: &muru_edge::metrics::Sample, name: &str| -> Option<String> {
        sample
            .labels
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
    };
    let phase_sum = |reading: &mut Reading, phase: Option<String>, value: f64| {
        if let Some(index) = phase.and_then(|phase| {
            muru_dashboard::history::PHASES
                .iter()
                .position(|name| *name == phase)
        }) {
            reading.phase_sums[index] += value;
        }
    };

    for sample in samples {
        let histogram = match sample.name.as_str() {
            "muru_requests_total" => {
                reading.requests_total += sample.value;

                if label(sample, "status").as_deref() == Some("5xx") {
                    reading.errors_total += sample.value;
                }

                continue;
            }
            "muru_requests_in_flight" => {
                reading.in_flight += sample.value.max(0.0) as u64;
                continue;
            }
            "muru_websocket_connections" => {
                reading.websockets += sample.value.max(0.0) as u64;
                continue;
            }
            "muru_capacity_utilization" => {
                reading.utilization = reading.utilization.max(sample.value);
                continue;
            }
            "muru_edge_cpu_seconds_total" => {
                reading.edge_cpu_seconds += sample.value;
                continue;
            }

            // The queue is a phase of the older family alone, and the
            // served requests' time is the sum the phases are set beside.
            "muru_request_duration_seconds_sum" => {
                match label(sample, "phase").as_deref() {
                    Some("served") => reading.total_sum += sample.value,
                    Some("queue") => {
                        phase_sum(&mut reading, Some("queue".to_owned()), sample.value)
                    }
                    _ => {}
                }

                continue;
            }
            "muru_request_phase_seconds_sum" => {
                // The queue is a phase of this family too, and is taken
                // from the older one above.

                let phase = label(sample, "phase");

                if phase.as_deref() != Some("queue") {
                    phase_sum(&mut reading, phase, sample.value);
                }

                continue;
            }
            "muru_request_duration_seconds_bucket"
                if label(sample, "phase").as_deref() == Some("served") =>
            {
                &mut buckets
            }
            "muru_request_gil_wait_seconds_bucket" => &mut gil_wait,
            "muru_request_loop_held_seconds_bucket" => &mut loop_held,
            "muru_request_gc_pause_seconds_bucket" => &mut gc_pause,
            "muru_edge_loop_lag_seconds_bucket" => &mut edge_lag,
            _ => continue,
        };

        let bound = match label(sample, "le").as_deref() {
            Some("+Inf") => f64::INFINITY,
            Some(text) => text.parse().unwrap_or(f64::INFINITY),
            None => continue,
        };

        let entry = histogram.entry(bound.to_bits()).or_insert((bound, 0.0));
        entry.1 += sample.value;
    }

    let ordered = |buckets: Buckets| {
        let mut ordered: Vec<(f64, f64)> = buckets.into_values().collect();
        ordered.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        ordered
    };
    reading.buckets = ordered(buckets);
    reading.gil_wait_buckets = ordered(gil_wait);
    reading.loop_held_buckets = ordered(loop_held);
    reading.gc_pause_buckets = ordered(gc_pause);
    reading.edge_lag_buckets = ordered(edge_lag);
    reading
}

/// The phases the latency table gives the mean of, then those that
/// with the edge's make up Muru's share.
const LATENCY_PHASES: [&str; 8] = [
    "edge", "queue", "pickup", "gil", "loop", "handler", "transit", "return",
];

/// How long the latency table looks back.
const LATENCY_WINDOW: Duration = Duration::from_secs(60);

/// What the edge's counters said of one worker group's requests at a
/// reading: how many had completed, how many of them a worker or an
/// upstream took, those ones' total time and its histogram, and their
/// time in each of `LATENCY_PHASES`.
#[derive(Debug, Clone, Default, PartialEq)]
struct GroupCounters {
    requests: f64,
    served: f64,
    total_sum: f64,
    buckets: Vec<(f64, f64)>,
    phase_sums: [f64; LATENCY_PHASES.len()],
}

/// One reading: each group's counters by app, release and group.
type GroupReading = BTreeMap<(String, String, String), GroupCounters>;

/// The last minute's requests by app, release and worker group (design
/// specification section 10.7), from a reading a second of the edge's
/// counters: the table is what grew between the oldest reading kept and
/// the newest.
#[derive(Debug, Default)]
pub struct GroupLatency {
    readings: VecDeque<(Instant, GroupReading)>,
}

impl GroupLatency {
    /// Take a reading of the edge's `samples` at `now`.
    pub fn observe(&mut self, now: Instant, samples: &[muru_edge::metrics::Sample]) {
        let mut groups = GroupReading::new();

        for sample in samples {
            let label = |name: &str| {
                sample
                    .labels
                    .iter()
                    .find(|(key, _)| key == name)
                    .map(|(_, value)| value.as_str())
            };
            let place = |phase: Option<&str>| {
                phase.and_then(|phase| LATENCY_PHASES.iter().position(|name| *name == phase))
            };
            let duration = sample.name.starts_with("muru_request_duration_seconds_");
            let phase = label("phase");

            if !duration && !sample.name.starts_with("muru_request_phase_seconds_sum") {
                continue;
            }

            let (Some(app), Some(release), Some(group)) =
                (label("app"), label("release"), label("group"))
            else {
                continue;
            };

            let key = (app.to_owned(), release.to_owned(), group.to_owned());

            match (sample.name.as_str(), phase) {
                ("muru_request_duration_seconds_count", Some("total")) => {
                    groups.entry(key).or_default().requests += sample.value;
                }
                ("muru_request_duration_seconds_count", Some("served")) => {
                    groups.entry(key).or_default().served += sample.value;
                }
                ("muru_request_duration_seconds_sum", Some("served")) => {
                    groups.entry(key).or_default().total_sum += sample.value;
                }
                ("muru_request_duration_seconds_bucket", Some("served")) => {
                    let bound = match label("le") {
                        Some("+Inf") | None => f64::INFINITY,
                        Some(text) => text.parse().unwrap_or(f64::INFINITY),
                    };

                    let buckets = &mut groups.entry(key).or_default().buckets;

                    match buckets.iter_mut().find(|(le, _)| *le == bound) {
                        Some((_, count)) => *count += sample.value,
                        None => buckets.push((bound, sample.value)),
                    }
                }
                ("muru_request_duration_seconds_sum", Some("queue")) => {
                    groups.entry(key).or_default().phase_sums[1] += sample.value;
                }
                ("muru_request_phase_seconds_sum", phase) => {
                    // The queue is taken from the older family above.

                    if phase != Some("queue")
                        && let Some(index) = place(phase)
                    {
                        groups.entry(key).or_default().phase_sums[index] += sample.value;
                    }
                }
                _ => {}
            }
        }

        for counters in groups.values_mut() {
            counters
                .buckets
                .sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        }

        self.readings.push_back((now, groups));

        while self
            .readings
            .front()
            .is_some_and(|(at, _)| now.saturating_duration_since(*at) > LATENCY_WINDOW)
        {
            self.readings.pop_front();
        }
    }

    /// The table's rows: the groups that completed a request between
    /// the oldest reading kept and the newest, by app, release and
    /// group.
    pub fn rows(&self) -> Vec<muru_dashboard::LatencyRow> {
        let (Some((from, oldest)), Some((to, newest))) =
            (self.readings.front(), self.readings.back())
        else {
            return Vec::new();
        };

        let seconds = to.saturating_duration_since(*from).as_secs_f64();

        if seconds <= 0.0 {
            return Vec::new();
        }

        let nothing = GroupCounters::default();
        let ms = |seconds: f64| muru_dashboard::history::describe_ms(seconds * 1e3);

        newest
            .iter()
            .filter_map(|(key, now)| {
                // A group whose counters went back is a new edge's:
                // what it has counted is all since.

                let before = oldest
                    .get(key)
                    .filter(|before| before.requests <= now.requests)
                    .unwrap_or(&nothing);
                let requests = now.requests - before.requests;

                if requests <= 0.0 {
                    return None;
                }

                let buckets: Vec<(f64, f64)> = now
                    .buckets
                    .iter()
                    .map(|(le, count)| {
                        let was = before
                            .buckets
                            .iter()
                            .find(|(bound, _)| bound == le)
                            .map_or(0.0, |(_, count)| *count);
                        (*le, (count - was).max(0.0))
                    })
                    .collect();

                // The times are of the requests that were served: one the
                // edge refused or answered itself took none of them. A
                // group that served none has no time to show.

                let served = now.served - before.served;
                let each = |now: f64, before: f64| {
                    if served > 0.0 {
                        (now - before).max(0.0) / served
                    } else {
                        0.0
                    }
                };
                let time = |seconds: f64| {
                    if served > 0.0 {
                        ms(seconds)
                    } else {
                        "-".to_owned()
                    }
                };
                let mean = |index: usize| each(now.phase_sums[index], before.phase_sums[index]);
                let total = each(now.total_sum, before.total_sum);
                let muru = mean(0) + mean(6) + mean(7);
                let rate = requests / seconds;

                Some(muru_dashboard::LatencyRow {
                    release: format!("{}@{}", key.0, key.1),
                    group: key.2.clone(),
                    rate: if rate >= 10.0 {
                        format!("{rate:.0}")
                    } else {
                        format!("{rate:.1}")
                    },
                    p95: time(muru_dashboard::history::quantile(&buckets, 0.95)),
                    edge: time(mean(0)),
                    queue: time(mean(1)),
                    pickup: time(mean(2)),
                    gil: time(mean(3)),
                    event_loop: time(mean(4)),
                    handler: time(mean(5)),
                    muru_share: if total > 0.0 {
                        format!("{:.1}%", (muru / total * 100.0).min(100.0))
                    } else {
                        String::new()
                    },
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod latency_tests {
    use super::*;

    fn sample(
        name: &str,
        group: &str,
        extra: &[(&str, &str)],
        value: f64,
    ) -> muru_edge::metrics::Sample {
        let mut labels = vec![
            ("app".to_owned(), "shop".to_owned()),
            ("release".to_owned(), "r1".to_owned()),
            ("group".to_owned(), group.to_owned()),
        ];
        labels.extend(
            extra
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned())),
        );

        muru_edge::metrics::Sample {
            name: name.to_owned(),
            labels,
            value,
        }
    }

    /// A reading of `requests` served and as many refused.
    fn reading(group: &str, requests: f64) -> Vec<muru_edge::metrics::Sample> {
        let duration = "muru_request_duration_seconds";
        let phase = "muru_request_phase_seconds_sum";

        vec![
            sample(
                &format!("{duration}_count"),
                group,
                &[("phase", "total")],
                requests * 2.0,
            ),
            sample(
                &format!("{duration}_count"),
                group,
                &[("phase", "served")],
                requests,
            ),
            sample(
                &format!("{duration}_sum"),
                group,
                &[("phase", "served")],
                requests * 0.010,
            ),
            sample(
                &format!("{duration}_sum"),
                group,
                &[("phase", "queue")],
                requests * 0.002,
            ),
            sample(
                &format!("{duration}_bucket"),
                group,
                &[("phase", "served"), ("le", "0.005")],
                0.0,
            ),
            sample(
                &format!("{duration}_bucket"),
                group,
                &[("phase", "served"), ("le", "0.025")],
                requests,
            ),
            sample(
                &format!("{duration}_bucket"),
                group,
                &[("phase", "served"), ("le", "+Inf")],
                requests,
            ),
            sample(phase, group, &[("phase", "queue")], requests * 0.002),
            sample(phase, group, &[("phase", "edge")], requests * 0.0005),
            sample(phase, group, &[("phase", "transit")], requests * 0.0003),
            sample(phase, group, &[("phase", "return")], requests * 0.0002),
            sample(phase, group, &[("phase", "handler")], requests * 0.006),
        ]
    }

    #[test]
    fn the_latency_table_has_what_grew_over_the_minute_for_each_group() {
        let start = Instant::now();
        let mut latency = GroupLatency::default();
        assert!(latency.rows().is_empty());

        let both = |api: f64, default: f64| {
            let mut samples = reading("api", api);
            samples.extend(reading("default", default));
            samples
        };

        latency.observe(start, &both(100.0, 50.0));
        latency.observe(start + Duration::from_secs(10), &both(300.0, 50.0));

        // The default group completed nothing since, so it has no row.

        let rows = latency.rows();
        assert_eq!(rows.len(), 1);

        let row = &rows[0];
        assert_eq!(
            (row.release.as_str(), row.group.as_str()),
            ("shop@r1", "api")
        );
        assert_eq!(row.rate, "40");
        assert_eq!(row.edge, "500 µs");
        assert_eq!(row.queue, "2.0 ms");
        assert_eq!(row.pickup, "0 µs");
        assert_eq!(row.handler, "6.0 ms");
        assert_eq!(row.muru_share, "10.0%");
        assert_eq!(row.p95, "24.0 ms");

        // A reading over a minute old is dropped.

        latency.observe(start + Duration::from_secs(65), &both(300.0, 80.0));
        let rows = latency.rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].group, "default");

        // A group that only refused has its rate and no times.

        let mut refused = both(300.0, 80.0);
        refused.push(sample(
            "muru_request_duration_seconds_count",
            "api",
            &[("phase", "total")],
            600.0,
        ));
        latency.observe(start + Duration::from_secs(66), &refused);
        let rows = latency.rows();
        assert_eq!(rows[0].group, "api");
        assert_eq!((rows[0].p95.as_str(), rows[0].queue.as_str()), ("-", "-"));
        assert_eq!(rows[0].muru_share, "");
    }
}
