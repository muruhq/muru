//! The data behind the development dashboard (design specification section
//! 10.7): figures from the edge's access log and worker pools, and the
//! lines the host and workers wrote.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime};

use muru_dashboard::{Data, History, MetricsSource, RequestRow, Sampler, Source, Summary, Worker};
use muru_edge::Pools;
use muru_edge::access::{AccessLog, RING_CAPACITY, Record, format_bytes, format_duration};

use muru_controller::logs::Logs;

/// How far back the summary looks.
const WINDOW: Duration = Duration::from_secs(60);
/// Rows of recent requests shown.
const REQUEST_ROWS: usize = 50;
/// Log lines shown.
const LOG_LINES: usize = 200;
/// Open WebSockets listed.
const SOCKET_ROWS: usize = 200;

/// What the dashboard reads from.
pub struct Inputs {
    /// Whether this is a development run (section 13.1).
    pub development: bool,
    /// The application name.
    pub app: String,
    /// The application as the release names it, for the worker pages.
    pub label: String,
    /// The host's control connection, which the worker pages ask through.
    pub host: crate::run_admin::SharedHostLink,
    /// Where the application is served.
    pub listen: SocketAddr,
    /// Where it is served over TLS, when it is.
    pub https: Option<SocketAddr>,
    /// When the run started.
    pub started: Instant,
    /// The same moment by the clock, for the header.
    pub started_at: SystemTime,
    /// The project directory the run serves.
    pub project: std::path::PathBuf,
    /// The current release number.
    pub release: Arc<AtomicU32>,
    /// The worker pools.
    pub pools: Arc<Pools>,
    /// The listeners' connection counts (section 4.18).
    pub connections: muru_edge::ConnectionCounts,
    /// The access log.
    pub access_log: Arc<AccessLog>,
    /// The file systems and the cgroup, for the metrics.
    pub system: Arc<crate::run_admin::SystemSamples>,
    /// Recent host and worker output.
    pub logs: Logs,
    /// What the Processes section shows (section 13.10).
    pub processes: Arc<crate::run_admin::RunProcesses>,
    /// The request records a development run keeps (section 11.7).
    pub recorder: Option<Arc<muru_edge::recorder::Recorder>>,
    /// The run's tunnel, when it has one (section 13.17).
    pub tunnel: Option<crate::run_tunnel::Shared>,
}

/// Bind the dashboard's address, which must be on loopback.
pub async fn bind(address: &str) -> anyhow::Result<tokio::net::TcpListener> {
    let address: SocketAddr = muru_config::listen::tcp(address)
        .map_err(|_| anyhow::anyhow!("{address:?} is not an address such as 127.0.0.1:8081"))?;
    anyhow::ensure!(
        address.ip().is_loopback(),
        "the dashboard is only served on loopback addresses"
    );
    muru_dashboard::bind(address).await
}

/// Serve the dashboard on `listener` in the background. Returns its
/// address.
pub async fn start(
    listener: tokio::net::TcpListener,
    inputs: Inputs,
) -> anyhow::Result<SocketAddr> {
    let bound = listener.local_addr()?;
    let pools = Arc::clone(&inputs.pools);
    let access_log = Arc::clone(&inputs.access_log);
    let connections = inputs.connections.clone();
    let system = Arc::clone(&inputs.system);
    let metered = Arc::clone(&inputs.processes);
    let metrics: MetricsSource = Arc::new(move || {
        let pools = Arc::clone(&pools);
        let access_log = Arc::clone(&access_log);
        let connections = connections.clone();
        let system = Arc::clone(&system);
        let metered = Arc::clone(&metered);

        Box::pin(async move {
            crate::run_admin::metrics_text(&pools, &access_log, &connections, &system, &metered)
                .await
        })
    });

    // Section 10.7: a point of history a second for the charts, from
    // the same counters the metrics show.

    let history = Arc::new(History::new());
    let recorder = Arc::clone(&history);
    let debug = crate::run_admin::debug_source(
        Arc::clone(&inputs.host),
        inputs.label.clone(),
        Arc::clone(&inputs.release),
    );
    let sampled_pools = Arc::clone(&inputs.pools);
    let sampled_log = Arc::clone(&inputs.access_log);
    let sampled_connections = inputs.connections.clone();
    let sampled_processes = Arc::clone(&inputs.processes);
    tokio::spawn(async move {
        let mut sampler = Sampler::default();
        let mut ticks = tokio::time::interval(Duration::from_secs(1));

        loop {
            ticks.tick().await;
            let routing = sampled_pools.current();
            let samples =
                sampled_processes.edge_samples(&sampled_log, &routing, &sampled_connections);
            let workers = routing.default_pool().workers().len() as u64;
            let reading = muru_controller::dashboard::reading(&samples, workers);
            let now = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |since| since.as_secs());

            if let Some(point) = sampler.observe(now, reading) {
                recorder.record(point);
            }
        }
    });
    let run_processes = Arc::clone(&inputs.processes);
    let processes: muru_dashboard::ProcessesSource = Arc::new(move || {
        let run_processes = Arc::clone(&run_processes);
        Box::pin(async move {
            let answer = run_processes.snapshot(Default::default()).await;
            serde_json::to_value(answer).map_err(|error| error.to_string())
        })
    });
    let requests = request_source(inputs.recorder.clone(), &inputs.app, bound);
    let summarized = Arc::clone(&history);
    let source: Source = Arc::new(move || collect(&inputs, &summarized));
    tokio::spawn(async move {
        if let Err(error) = muru_dashboard::serve(
            listener, source, metrics, history, debug, processes, requests,
        )
        .await
        {
            tracing::warn!(%error, "the dashboard stopped");
        }
    });
    Ok(bound)
}

/// Section 10.7: a request's record for its page, its panels drawn from
/// their templates and sanitized as the toolbar draws them.
fn request_source(
    recorder: Option<Arc<muru_edge::recorder::Recorder>>,
    app: &str,
    bound: SocketAddr,
) -> muru_dashboard::RequestSource {
    let renderer = muru_edge::panels::Renderer::new(Some(&format!("http://{bound}/")));
    let app = app.to_owned();

    Arc::new(move |request_id: &str| {
        let Some(recorder) = &recorder else {
            return Err(format!(
                "{app} is not served by muructl run in development mode, which alone keeps \
                 request records"
            ));
        };

        let record = recorder.get(request_id).ok_or_else(|| {
            format!(
                "Request {request_id} is no longer kept: the run keeps the records of its last \
                 {} requests.",
                muru_edge::recorder::CAPACITY
            )
        })?;

        Ok(request_view(&record, &renderer))
    })
}

/// A record as the request page shows it.
pub fn request_view(
    record: &muru_proto::admin::v1::RequestRecord,
    renderer: &muru_edge::panels::Renderer,
) -> muru_dashboard::RequestView {
    let summary = if record.in_progress {
        format!("{} {} (in progress)", record.method, record.target)
    } else {
        format!(
            "{} {} {} in {}",
            record.method,
            record.target,
            record.status,
            format_duration(Duration::from_secs_f64(record.total_ms.max(0.0) / 1000.0))
        )
    };

    // A request that came through the run's tunnel says so, with the
    // address its visitor had (section 13.17).

    let summary = if muru_edge::tunnel::names(&record.listener) {
        format!("{summary}, through the tunnel from {}", record.client)
    } else {
        summary
    };

    muru_dashboard::RequestView {
        request_id: record.request_id.clone(),
        summary,
        in_progress: record.in_progress,
        json: serde_json::to_value(record).unwrap_or_default(),
        panels: record
            .panels
            .iter()
            .map(|panel| muru_dashboard::PanelView {
                name: panel.name.clone(),
                title: panel.title.clone(),
                html: renderer.render(panel),
            })
            .collect(),
        stylesheet: muru_edge::panels::STYLESHEET,
    }
}

fn collect(inputs: &Inputs, history: &History) -> Data {
    let now = SystemTime::now();

    // Rate and errors come from the per-second counters, which are exact
    // at any load. The record ring is bounded, so under load it reaches
    // back less than a minute: the percentiles and the request rows are
    // taken from whatever it covers.

    let minute = inputs.access_log.last_minute();
    let records = inputs.access_log.recent(RING_CAPACITY);
    let recent: Vec<&Record> = records
        .iter()
        .filter(|record| record.websocket.is_none())
        .filter(|record| {
            now.duration_since(record.started)
                .map_or(true, |age| age <= WINDOW)
        })
        .collect();
    let mut totals: Vec<Duration> = recent.iter().map(|record| record.total).collect();
    totals.sort();
    let percentile = |fraction: f64| -> String {
        if totals.is_empty() {
            return "-".to_owned();
        }

        let index = ((totals.len() - 1) as f64 * fraction).round() as usize;
        format_duration(totals[index])
    };
    let workers: Vec<Worker> = inputs
        .pools
        .current()
        .default_pool()
        .workers()
        .into_iter()
        .map(|worker| Worker {
            index: worker.index,
            link: worker.path.display().to_string(),
            slots: worker.slots,
            busy: worker.in_flight,
            threads: muru_dashboard::SlotSide::of(worker.threads_busy, worker.threads),
            event_loop: muru_dashboard::SlotSide::of(worker.loop_busy, worker.loop_slots),
        })
        .collect();
    let websockets = muru_controller::dashboard::websockets_view(muru_edge::endpoints::report(
        &inputs.access_log,
        "",
        SOCKET_ROWS,
    ));

    // In flight is what the metric of that name counts, requests not
    // yet answered, with the WebSockets open beside it; a worker's busy
    // slots include a socket holding one, as muru_slots_busy does.

    let summary = Summary {
        rate: format!("{:.1}", minute.requests as f64 / minute.seconds as f64),
        p50: percentile(0.5),
        p95: percentile(0.95),
        errors: minute.errors,
        in_flight: inputs.access_log.metrics().in_flight(),
        websockets: websockets.open,
        ..Summary::default()
    }
    .with_breakdown(
        history.breakdown(),
        inputs
            .system
            .limits()
            .lock()
            .expect("limits report poisoned")
            .as_ref()
            .and_then(|limits| limits.cpu_throttled_share),
    );
    let requests = records
        .iter()
        .rev()
        .take(REQUEST_ROWS)
        .map(|record| RequestRow {
            time: muru_common::log::full(record.started),
            status: record.status,
            status_class: record.status / 100,
            reason: match &record.websocket {
                Some(end) => format!("websocket closed by {}, code {}", end.by, end.code),
                None => record.reason.clone(),
            },
            method: record.method.clone(),
            target: record.target.clone(),
            bytes: format_bytes(record.bytes),
            total: format_duration(record.total),
            bar: muru_dashboard::phasebar::bar(&muru_dashboard::phasebar::Times {
                total: record.total,
                queue: record.queue,
                application: record.application,
                phases: [
                    record.phases.edge,
                    record.phases.transit,
                    record.phases.pickup,
                    record.phases.gil,
                    record.phases.prepare,
                    record.phases.event_loop,
                    record.phases.handler,
                    record.phases.returning,
                    record.phases.body,
                ],
                gil_wait: record.waits.gil_wait,
                gc_pause: record.waits.gc_pause,
                loop_held: record.waits.loop_held,
            }),
            worker: record
                .worker
                .map_or_else(|| "-".to_owned(), |worker| worker.to_string()),
            request_id: record.request_id.clone(),
            tunnel: muru_edge::tunnel::names(&record.listener).then(|| record.client.to_string()),
        })
        .collect();
    Data {
        app: inputs.app.clone(),
        target: format!(
            "{}@r{}",
            inputs.label,
            inputs.release.load(Ordering::Relaxed)
        ),
        release: inputs.release.load(Ordering::Relaxed),
        uptime: muru_dashboard::uptime(inputs.started.elapsed()),
        project: inputs.project.display().to_string(),
        started: muru_common::log::full(inputs.started_at),
        development: inputs.development,
        listen: inputs.listen.to_string(),
        https: inputs.https.map(|address| address.to_string()),
        tunnel: inputs.tunnel.as_ref().map(|tunnel| tunnel.shown()),
        summary,
        workers,
        requests,
        websockets,
        logs: inputs
            .logs
            .recent(LOG_LINES)
            .iter()
            .map(|line| muru_dashboard::LogLine::parse(line))
            .collect(),
        records: inputs.recorder.is_some(),
    }
}
