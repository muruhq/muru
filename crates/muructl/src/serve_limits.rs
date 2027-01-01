//! `muructl serve`'s container limits while it runs (design
//! specification sections 7.7 and 13.9, ADR 0061): read again at every
//! memory check, a change logged and the start warnings given again
//! against it, a spool quota taken from the headroom set again, the
//! memory guard driven from the workers' reports, and what `muructl
//! status` and `/status` show kept up to date.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use muru_controller::cgroup::Limits;
use muru_controller::guard::{self, Action, Asked, Guard};
use muru_controller::host::{HostSpec, MemoryReplacement, WorkerStatus};
use muru_proto::admin::v1 as pb;

/// What `muructl status` and `/status` show of the limits, shared with
/// the admin services.
pub type SharedReport = Arc<Mutex<Option<pb::CgroupLimits>>>;

/// How a request body spool's quota follows the limits: in memory under
/// a memory limit it is the headroom unless one was set.
pub struct Spool {
    /// The spool the edge writes to.
    pub spool: Arc<muru_edge::uploads::Spool>,
    /// What serve's settings make of its quota under given limits.
    pub rule: crate::serve::SpoolRule,
}

/// The container's limits as one run watches them.
pub struct Watch {
    limits: Limits,
    guard: Guard,
    asked: Asked,
    interval: Duration,
    measures: HashMap<String, muru_config::Measure>,
    default_measure: muru_config::Measure,
    /// Each group's start timeout, which the guard waits for a
    /// replacement (issue 1137), and the release's for the default group.
    starts: HashMap<String, Duration>,
    default_start: Duration,
    owner: String,
    host_rss: Option<u64>,
    spool: Option<Spool>,
    report: SharedReport,
    /// The cgroup's `cpu.stat` over the last minute (issue 1295).
    throttling: muru_controller::cgroup::Throttling,
}

impl Watch {
    /// Watch `limits` for the release `spec` describes, as `owner`,
    /// `app@release`, keeping what status shows in `report`.
    pub fn new(
        limits: Limits,
        spec: &HostSpec,
        most: Option<&HashMap<String, u32>>,
        owner: String,
        spool: Option<Spool>,
        report: SharedReport,
    ) -> Self {
        let mut watch = Self {
            limits,
            guard: Guard::default(),
            asked: asked(spec, most),
            interval: Duration::from_millis(spec.memory.check_interval_ms.max(250)),
            measures: spec
                .groups
                .iter()
                .map(|group| (group.name.clone(), group.memory.measure))
                .collect(),
            default_measure: spec.memory.measure,
            starts: spec
                .groups
                .iter()
                .map(|group| {
                    (
                        group.name.clone(),
                        Duration::from_millis(group.timeouts.start_timeout_ms),
                    )
                })
                .collect(),
            default_start: spec.start_timeout,
            owner,
            host_rss: None,
            spool,
            report,
            throttling: muru_controller::cgroup::Throttling::default(),
        };
        watch.refresh(&[], &[], &[]);
        watch
    }

    /// How often the limits are read: the release's memory check.
    pub fn interval(&self) -> Duration {
        self.interval
    }

    /// The worker the guard chose is scaled in rather than replaced.
    pub fn scaled_in(&mut self) {
        self.guard.scaled_in();
    }

    /// Say what the configuration gets against the limits as they are, at
    /// the start and when they have changed.
    pub fn compare(&self) {
        if let Some(note) = guard::note(&self.limits, &self.asked) {
            muru_common::muru_println!("{note}");
        }

        for warning in guard::warnings(&self.limits, &self.asked) {
            muru_common::muru_println!("warning: {warning}");
        }
    }

    /// The host has said what it holds. The first time, once the
    /// application is imported, that is said, with the warning a preload
    /// that would not fit when copied gets.
    pub fn host(&mut self, rss: Option<u64>) {
        let Some(rss) = rss.filter(|rss| *rss > 0) else {
            return;
        };

        let first = self.host_rss.is_none();
        self.host_rss = Some(rss);

        if !first {
            return;
        }

        muru_common::muru_println!(
            "the host holds {} once the application is imported",
            muru_config::format_size_approx(rss)
        );

        let asked = Asked {
            host: Some(rss),
            hard_limits: None,
            ..self.asked.clone()
        };

        for warning in guard::warnings(&self.limits, &asked)
            .into_iter()
            .filter(|warning| warning.starts_with("the host holds"))
        {
            muru_common::muru_println!("warning: {warning}");
        }

        self.asked.host = Some(rss);
    }

    /// One memory check: the limits read again, a change said, and the
    /// guard's decision on the workers' last reports, the replacements
    /// for memory under way and the services' instances.
    pub fn check(
        &mut self,
        workers: &[WorkerStatus],
        replacing: &[MemoryReplacement],
        holders: &[guard::Holder],
    ) -> Action {
        let now = self.limits.again();
        let changes = now.changes(&self.limits);

        // Issue 1295: the cgroup's CPU counters grow whether a limit
        // changed or not, so what was just read of them is kept.

        self.limits.cpu_stat = now.cpu_stat;

        if !changes.is_empty() {
            muru_common::muru_println!("container limits changed: {}", changes.join(", "));
            self.limits = now;
            self.compare();

            if let Some(spool) = &self.spool {
                let (quota, note) = spool.rule.spool_quota_under(Some(&self.limits));
                spool.spool.set_quota(Some(quota));

                if let Some(note) = note {
                    muru_common::muru_println!("{note}");
                }
            }
        }

        self.refresh(workers, replacing, holders)
    }

    /// Read what is used, run the guard when there is a memory limit,
    /// and update the report.
    fn refresh(
        &mut self,
        workers: &[WorkerStatus],
        replacing: &[MemoryReplacement],
        holders: &[guard::Holder],
    ) -> Action {
        let memory = self.limits.memory();
        let mut workers = self.workers(workers);

        workers.extend(replacing.iter().map(|replacement| {
            let name = muru_common::worker::WorkerName::new(&replacement.group, replacement.index);

            guard::Worker {
                owner: self.owner.clone(),
                group: name.group.clone(),
                index: replacement.index,
                name: name.to_string(),
                pid: replacement.pid,
                size: 0,
                measure: "",
                replacing: true,
                start_timeout: self.start_timeout(&replacement.group),
            }
        }));

        let hosts = self.host_rss.unwrap_or(0);

        let action = match memory {
            Some(memory) => self.guard.check(memory, &workers, holders, hosts),
            None => Action::Nothing,
        };

        let throttled = self
            .throttling
            .record(std::time::Instant::now(), self.limits.cpu_stat);

        *self.report.lock().expect("limits report poisoned") = Some(guard::report(
            &self.limits,
            memory,
            workers.iter().map(|worker| worker.size).sum(),
            holders.iter().map(|holder| holder.size).sum(),
            hosts,
            Some(&self.guard),
            throttled,
        ));

        action
    }

    /// The workers as the guard sees them, each measured by its group's
    /// policy.
    fn workers(&self, workers: &[WorkerStatus]) -> Vec<guard::Worker> {
        workers
            .iter()
            .map(|worker| {
                let measure = self
                    .measures
                    .get(&worker.group)
                    .copied()
                    .unwrap_or(self.default_measure);

                let (size, measure) = match measure {
                    muru_config::Measure::Uss => (worker.uss, "uss"),
                    muru_config::Measure::Pss => (worker.pss, "pss"),
                    muru_config::Measure::Rss => (worker.rss, "rss"),
                };

                let name = muru_common::worker::WorkerName::new(&worker.group, worker.index);

                guard::Worker {
                    owner: self.owner.clone(),
                    group: name.group.clone(),
                    index: worker.index,
                    name: name.to_string(),
                    pid: worker.pid,
                    size: size.unwrap_or(0),
                    measure,
                    replacing: false,
                    start_timeout: self.start_timeout(&worker.group),
                }
            })
            .collect()
    }

    /// A group's start timeout, the release's for the default group.
    fn start_timeout(&self, group: &str) -> Duration {
        self.starts
            .get(group)
            .copied()
            .unwrap_or(self.default_start)
    }
}

/// What the release asks of the limits: its workers over every group,
/// a group with a scaling policy at its most, and the hard limits times
/// them.
fn asked(spec: &HostSpec, most: Option<&HashMap<String, u32>>) -> Asked {
    let count = |name: &str, processes: usize| {
        most.and_then(|most| most.get(name))
            .map_or(processes, |most| (*most as usize).max(processes))
    };
    let groups = std::iter::once((
        count(muru_edge::routing::DEFAULT_GROUP, spec.processes),
        spec.memory.hard_limit,
    ))
    .chain(
        spec.groups
            .iter()
            .map(|group| (count(&group.name, group.processes), group.memory.hard_limit)),
    );

    let mut asked = Asked {
        groups: 1 + spec.groups.len(),
        ..Asked::default()
    };

    for (processes, hard_limit) in groups {
        asked.workers += processes;

        if let Some(limit) = hard_limit {
            let (total, count) = asked.hard_limits.unwrap_or((0, 0));
            asked.hard_limits = Some((total + limit * processes as u64, count + 1));
        }
    }

    asked
}
