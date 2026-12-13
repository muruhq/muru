//! The samples a controller adds to the edge's (design specification
//! section 11.1, issue 1325): what a release's workers report, the
//! counts kept of a release, what its autoscalers want and have done,
//! the services and the memory budget. The daemon, a development run
//! and `muructl serve` each feed these builders their own state, so a
//! family is assembled in one place whichever of them exports it. Which
//! modes export a family is recorded in `muru_edge::metrics::FAMILIES`.

use std::collections::BTreeMap;
use std::time::Instant;

use muru_edge::metrics::Sample;

use crate::host::WorkerStatus;
use crate::scaling::GroupScaling;
use crate::services::Service;

/// The samples of what one worker last reported (sections 7.6 and
/// 7.7): the requests it has served and has in flight, the modules it
/// has loaded, the pools its event loop runs synchronous code on, its
/// memory where the host measured it, and what it says of itself.
pub fn worker_samples(app: &str, release: &str, worker: &WorkerStatus) -> Vec<Sample> {
    let index = worker.index.to_string();
    let labels = [
        ("app", app),
        ("release", release),
        ("group", worker.group.as_str()),
        ("worker", index.as_str()),
    ];
    let mut samples = vec![
        Sample::new(
            "muru_worker_requests_total",
            &labels,
            worker.requests as f64,
        ),
        Sample::new(
            "muru_worker_requests_in_flight",
            &labels,
            worker.in_flight as f64,
        ),
    ];

    // Issue 753: the modules it has loaded since the fork.

    samples.extend(muru_edge::metrics::module_samples(
        &labels,
        worker.modules,
        worker.modules_us,
        worker.load_us,
    ));

    // Section 6.6: the pools an ASGI worker runs synchronous code on,
    // each of which fills while every new call waits.

    for (pool, busy, threads) in &worker.sync_pools {
        let mut labels = labels.to_vec();
        labels.push(("pool", pool.as_str()));
        samples.push(Sample::new(
            "muru_worker_sync_threads_busy",
            &labels,
            *busy as f64,
        ));
        samples.push(Sample::new(
            "muru_worker_sync_threads",
            &labels,
            *threads as f64,
        ));
    }

    // Section 7.3: the worker's own signals, its CPU time, its
    // histograms once it has observed anything and its garbage
    // collections.

    samples.extend(crate::host::signal_samples(app, release, worker));

    for (measure, bytes) in [
        ("rss", worker.rss),
        ("pss", worker.pss),
        ("uss", worker.uss),
    ] {
        let Some(bytes) = bytes else {
            continue;
        };

        let mut labels = labels.to_vec();
        labels.push(("measure", measure));
        samples.push(Sample::new(
            "muru_worker_memory_bytes",
            &labels,
            bytes as f64,
        ));
    }

    samples
}

/// What a controller keeps count of for a release, beside what its
/// workers report.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReleaseCounts {
    /// How long the host took to load the application, in milliseconds,
    /// once it has said (issue 753).
    pub load_ms: Option<u64>,
    /// The voluntary swaps waiting their turn in the host, by group
    /// (section 7.8).
    pub swaps_waiting: BTreeMap<String, u32>,
    /// The workers the host replaced, by group and reason, since the
    /// release started.
    pub recycles: BTreeMap<(String, String), u64>,
    /// The workers that exited, likewise.
    pub exits: BTreeMap<(String, String), u64>,
    /// The lines of the release's output its relay dropped (section
    /// 11.3), where it has a relay.
    pub output_dropped: Option<u64>,
}

impl ReleaseCounts {
    /// Count a host's event about a worker of `group` when it is a
    /// replacement or an exit, by its `reason`. A worker of no named
    /// group is the default group's, and an event that gives no reason
    /// is counted as `other`.
    pub fn count_event(&mut self, kind: &str, group: &str, reason: &str) {
        let counts = match kind {
            "worker.recycled" | "worker.timeout_killed" => &mut self.recycles,
            "worker.exited" | "worker.oom_killed" => &mut self.exits,
            _ => return,
        };

        let group = if group.is_empty() {
            muru_edge::routing::DEFAULT_GROUP
        } else {
            group
        };
        let reason = if reason.is_empty() { "other" } else { reason };

        *counts
            .entry((group.to_owned(), reason.to_owned()))
            .or_default() += 1;
    }

    /// The samples of the counts.
    pub fn samples(&self, app: &str, release: &str) -> Vec<Sample> {
        let of_release = [("app", app), ("release", release)];
        let mut samples = Vec::new();

        if let Some(ms) = self.load_ms {
            samples.push(Sample::new(
                "muru_release_load_seconds",
                &of_release,
                ms as f64 / 1000.0,
            ));
        }

        if let Some(dropped) = self.output_dropped {
            samples.push(Sample::new(
                "muru_app_output_dropped_total",
                &of_release,
                dropped as f64,
            ));
        }

        for (group, waiting) in &self.swaps_waiting {
            samples.push(Sample::new(
                "muru_worker_swaps_waiting",
                &[
                    ("app", app),
                    ("release", release),
                    ("group", group.as_str()),
                ],
                f64::from(*waiting),
            ));
        }

        // Sections 7.6 and 7.7: workers replaced and workers gone.

        for (name, counts) in [
            ("muru_worker_recycles_total", &self.recycles),
            ("muru_worker_exits_total", &self.exits),
        ] {
            for ((group, reason), count) in counts {
                samples.push(Sample::new(
                    name,
                    &[
                        ("app", app),
                        ("release", release),
                        ("group", group.as_str()),
                        ("reason", reason.as_str()),
                    ],
                    *count as f64,
                ));
            }
        }

        samples
    }
}

/// The samples of what a group's autoscaler wants and has done (section
/// 7.4).
pub fn scaler_samples(app: &str, release: &str, group: &GroupScaling, now: Instant) -> Vec<Sample> {
    let labels = [
        ("app", app),
        ("release", release),
        ("group", group.name.as_str()),
    ];
    let (outs, ins) = group.scaler.status(now).decisions;
    let mut samples = vec![
        Sample::new(
            "muru_workers_desired",
            &labels,
            f64::from(group.scaler.desired()),
        ),
        Sample::new(
            "muru_churn_reaps_total",
            &labels,
            f64::from(group.scaler.reaps()),
        ),
    ];

    for (direction, count) in [("out", outs), ("in", ins)] {
        let mut labels = labels.to_vec();
        labels.push(("direction", direction));
        samples.push(Sample::new(
            "muru_scaling_decisions_total",
            &labels,
            count as f64,
        ));
    }

    samples
}

/// A release as its controller knows it, for its samples.
#[derive(Debug, Clone, Copy)]
pub struct Release<'a> {
    /// The application.
    pub app: &'a str,
    /// The release.
    pub release: &'a str,
    /// The workers listening for requests, by group.
    pub ready: &'a [(String, usize)],
    /// What its workers last reported.
    pub workers: &'a [WorkerStatus],
    /// The counts kept of it.
    pub counts: &'a ReleaseCounts,
    /// Its groups' autoscalers; none for a development run, which has
    /// no autoscaler.
    pub scalers: &'a [GroupScaling],
}

/// Every sample of a release that the daemon, a development run and
/// `muructl serve` have in common: its workers ready, what its
/// autoscalers want, what its workers report and the counts kept of it.
pub fn release_samples(release: &Release<'_>, now: Instant) -> Vec<Sample> {
    let (app, id) = (release.app, release.release);
    let mut samples = Vec::new();

    for (group, workers) in release.ready {
        samples.push(Sample::new(
            "muru_workers_ready",
            &[("app", app), ("release", id), ("group", group.as_str())],
            *workers as f64,
        ));
    }

    for group in release.scalers {
        samples.extend(scaler_samples(app, id, group, now));
    }

    for worker in release.workers {
        samples.extend(worker_samples(app, id, worker));
    }

    samples.extend(release.counts.samples(app, id));
    samples
}

/// The samples of a service a supervisor runs (section 9.17), by the
/// name it is given: its instances by state, whether it is up, its
/// restarts, its exits, what its instances hold and when each started.
pub fn service_samples(name: &str, service: &Service) -> Vec<Sample> {
    let status = service.status();
    let label = [("service", name)];
    let mut samples = Vec::new();
    let mut states: BTreeMap<&str, u32> = BTreeMap::new();

    for instance in &status.instances {
        *states.entry(instance.state).or_default() += 1;
        let index = instance.index.to_string();

        if instance.started_unix_ms != 0 {
            samples.push(Sample::new(
                "muru_service_start_time_seconds",
                &[("service", name), ("instance", index.as_str())],
                instance.started_unix_ms as f64 / 1000.0,
            ));
        }

        // Issue 1008: what the instance's process group holds.

        if let Some(size) = instance.memory {
            samples.push(Sample::new(
                "muru_service_memory_bytes",
                &[
                    ("service", name),
                    ("instance", index.as_str()),
                    ("measure", crate::instance_memory::MEASURE),
                ],
                size as f64,
            ));
        }
    }

    for (state, count) in states {
        samples.push(Sample::new(
            "muru_service_instances",
            &[("service", name), ("state", state)],
            f64::from(count),
        ));
    }

    samples.push(Sample::new(
        "muru_service_up",
        &label,
        f64::from(u8::from(status.state == "running")),
    ));
    samples.push(Sample::new(
        "muru_service_restarts_total",
        &label,
        status.restarts as f64,
    ));

    for (outcome, count) in service.exits() {
        samples.push(Sample::new(
            "muru_service_exits_total",
            &[("service", name), ("outcome", outcome)],
            count as f64,
        ));
    }

    // Issue 1014: the instances stopped for memory.

    for (reason, count) in service.memory_stops() {
        samples.push(Sample::new(
            "muru_service_memory_stops_total",
            &[("service", name), ("reason", reason)],
            count as f64,
        ));
    }

    samples
}

/// The sample of the memory a budget admits workers against: the
/// node's under the daemon, and under `muructl serve` the container's
/// limit less the headroom kept under it. None without one.
pub fn budget_samples(memory: Option<u64>) -> Vec<Sample> {
    memory
        .map(|memory| Sample::new("muru_budget_memory_bytes", &[], memory as f64))
        .into_iter()
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    fn names(samples: &[Sample]) -> BTreeSet<&str> {
        samples.iter().map(|sample| sample.name.as_str()).collect()
    }

    #[test]
    fn a_worker_gives_every_family_it_reported_figures_for() {
        let worker = WorkerStatus {
            index: 2,
            group: "default".to_owned(),
            requests: 40,
            in_flight: 3,
            sync_pools: vec![("loop".to_owned(), 5, 8)],
            pss: Some(4096),
            ..WorkerStatus::default()
        };
        let samples = worker_samples("shop", "r1", &worker);
        let text = muru_edge::metrics::render(&samples);
        let of_worker = "app=\"shop\",release=\"r1\",group=\"default\",worker=\"2\"";

        for line in [
            format!("muru_worker_requests_total{{{of_worker}}} 40\n"),
            format!("muru_worker_requests_in_flight{{{of_worker}}} 3\n"),
            format!("muru_worker_sync_threads_busy{{{of_worker},pool=\"loop\"}} 5\n"),
            format!("muru_worker_sync_threads{{{of_worker},pool=\"loop\"}} 8\n"),
            format!("muru_worker_memory_bytes{{{of_worker},measure=\"pss\"}} 4096\n"),
            format!("muru_worker_modules_loaded_total{{{of_worker}}} 0\n"),
        ] {
            assert!(text.contains(&line), "{line} is not in {text}");
        }

        // What it did not measure has no sample.

        assert!(!text.contains("measure=\"rss\""), "{text}");
        assert!(!text.contains("muru_worker_cpu_seconds_total"), "{text}");
    }

    #[test]
    fn a_releases_counts_are_by_group_and_reason() {
        let mut counts = ReleaseCounts {
            load_ms: Some(1500),
            output_dropped: Some(7),
            ..ReleaseCounts::default()
        };
        counts.swaps_waiting.insert("default".to_owned(), 2);
        counts.count_event("worker.recycled", "", "max_requests");
        counts.count_event("worker.timeout_killed", "slow", "timeout");
        counts.count_event("worker.exited", "", "");
        counts.count_event("worker.exited", "", "");
        counts.count_event("worker.started", "", "");

        let text = muru_edge::metrics::render(&counts.samples("shop", "r1"));
        let of = "app=\"shop\",release=\"r1\"";

        for line in [
            format!("muru_release_load_seconds{{{of}}} 1.5\n"),
            format!("muru_app_output_dropped_total{{{of}}} 7\n"),
            format!("muru_worker_swaps_waiting{{{of},group=\"default\"}} 2\n"),
            format!(
                "muru_worker_recycles_total{{{of},group=\"default\",reason=\"max_requests\"}} 1\n"
            ),
            format!("muru_worker_recycles_total{{{of},group=\"slow\",reason=\"timeout\"}} 1\n"),
            format!("muru_worker_exits_total{{{of},group=\"default\",reason=\"other\"}} 2\n"),
        ] {
            assert!(text.contains(&line), "{line} is not in {text}");
        }

        assert!(ReleaseCounts::default().samples("shop", "r1").is_empty());
    }

    #[test]
    fn a_release_gives_its_ready_workers_and_its_autoscalers_figures() {
        let scalers = [GroupScaling::new(
            "default",
            crate::model::ScalingSpec::default(),
            2,
            None,
        )];
        let ready = [("default".to_owned(), 2)];
        let release = Release {
            app: "shop",
            release: "r1",
            ready: &ready,
            workers: &[],
            counts: &ReleaseCounts::default(),
            scalers: &scalers,
        };
        let samples = release_samples(&release, Instant::now());

        assert_eq!(
            names(&samples),
            BTreeSet::from([
                "muru_workers_ready",
                "muru_workers_desired",
                "muru_churn_reaps_total",
                "muru_scaling_decisions_total",
            ])
        );

        // A development run has no autoscaler, so it gives none of its
        // families.

        let without = Release {
            scalers: &[],
            ..release
        };

        assert_eq!(
            names(&release_samples(&without, Instant::now())),
            BTreeSet::from(["muru_workers_ready"])
        );
    }

    #[test]
    fn a_budget_without_memory_has_no_sample() {
        assert!(budget_samples(None).is_empty());
        assert_eq!(
            budget_samples(Some(1024)),
            [Sample::new("muru_budget_memory_bytes", &[], 1024.0)]
        );
    }
}
