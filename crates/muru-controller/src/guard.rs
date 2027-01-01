//! The memory guard (design specification sections 7.7 and 13.9, ADR
//! 0061): wherever the workers run in a cgroup with a `memory.max`, the
//! controller reads what is left under it at every memory check and,
//! with less than the headroom left, has the largest worker replaced,
//! or the largest managed server instance or service instance stopped
//! (issue 1014), one at a time. It stops, with a warning, while acting
//! cannot bring the cgroup back, and warns again only once the cgroup
//! has been above the headroom.
//!
//! The decision is here, apart from where the readings come from, so
//! `muructl serve` and the daemon make it the same way: each passes its
//! cgroup's reading, the workers it supervises with their size by their
//! own policy's measure, the instances with what their process groups
//! hold, and what its hosts hold.
//!
//! Also here, the warnings a configuration gets when it does not fit the
//! limits, given at start and again when a check finds them changed.

use std::time::{Duration, Instant};

use muru_config::format_size_approx as size;

use crate::cgroup::{CPUS_GUIDE, GUIDE, Limits, Memory};

/// How long a replacement may take before the guard stops waiting for
/// it: one that never becomes ready, as after repeated start failures,
/// must not hold the guard for good. A worker's is its group's start
/// timeout when that is longer (issue 1137), since its successor may
/// take that long to report.
const REPLACEMENT_WAIT: Duration = Duration::from_secs(120);

/// One worker as the guard sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worker {
    /// Whose worker it is: the release, as `app@release`.
    pub owner: String,
    /// Its group.
    pub group: String,
    /// Its index within the group.
    pub index: u32,
    /// Its name, as events give it: the index, or `group/index`.
    pub name: String,
    /// Its pid.
    pub pid: u32,
    /// Its own memory by its policy's measure, 0 before it has reported.
    pub size: u64,
    /// The measure `size` is in: `uss`, `pss` or `rss`.
    pub measure: &'static str,
    /// Whether its host is replacing it for memory, by its own limits or
    /// the guard's ask, and its successor has not yet taken its place.
    /// Such a replacement is the guard's one at a time (issue 662), and
    /// the worker is otherwise left out of the guard's reckoning.
    pub replacing: bool,
    /// How long its successor may take to report: its group's start
    /// timeout (section 7.6).
    pub start_timeout: Duration,
}

/// What a [`Holder`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HolderKind {
    /// An instance of a managed HTTP server release.
    Server,
    /// An instance of a service.
    Service,
}

/// A managed server instance or a service instance as the guard sees it
/// (issue 996): what its process group holds, measured by whoever
/// supervises it rather than reported, as a worker's is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holder {
    /// What it is.
    pub kind: HolderKind,
    /// Whose it is: the release, as `app@release`, of a server; the
    /// service's name.
    pub owner: String,
    /// Its index.
    pub index: u32,
    /// The pid of its process, which leads the group measured.
    pub pid: u32,
    /// What its process group holds, 0 before it has been measured.
    pub size: u64,
    /// The measure `size` is in: `pss` or `rss`.
    pub measure: &'static str,
    /// Whether it is its managed server release's only instance in
    /// service, which is acted on last (issue 1014): only once nothing
    /// else the guard could act on would bring the cgroup back.
    pub last: bool,
    /// Whether it is being stopped already, which leaves it out of the
    /// guard's choice.
    pub stopping: bool,
}

impl Holder {
    /// What it is, as a warning names it: `managed server shop@r2
    /// instance 0` or `service redis instance 0`.
    pub fn describe(&self) -> String {
        match self.kind {
            HolderKind::Server => format!("managed server {} instance {}", self.owner, self.index),
            HolderKind::Service => format!("service {} instance {}", self.owner, self.index),
        }
    }
}

/// What the guard asks for after a check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Nothing to do.
    Nothing,
    /// Replace this worker, with this reason, which goes in its
    /// `worker.recycled` event.
    Replace {
        /// The worker's release, `app@release`.
        owner: String,
        /// The worker's group.
        group: String,
        /// The worker's index within its group.
        index: u32,
        /// Its pid, so that a worker replaced since is left alone.
        pid: u32,
        /// Why, for the event.
        reason: String,
    },
    /// Stop this managed server instance or service instance, with this
    /// reason, as one over its hard limit is stopped (issue 1014).
    Stop {
        /// What it is.
        kind: HolderKind,
        /// Whose it is: the release, as `app@release`, or the service.
        owner: String,
        /// Its index.
        index: u32,
        /// Its pid, so that an instance started again since is left
        /// alone.
        pid: u32,
        /// What its process group holds.
        size: u64,
        /// Why, for the event.
        reason: String,
    },
    /// Acting would not help: log this warning.
    Hold(String),
}

/// The guard's state, as `muructl status` names it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    /// Nothing is being done.
    Watching,
    /// A worker is being replaced, or an instance stopped; the next
    /// waits until it has been.
    Replacing {
        owner: String,
        group: String,
        index: u32,
        name: String,
        pid: u32,
        left_before: u64,
        since: Instant,
        /// How long the guard waits for it before judging again.
        wait: Duration,
        /// Whether a successor takes its place: not when its group is
        /// scaled in by it instead (issue 623), nor for an instance, which
        /// is done with once its process has gone.
        successor: bool,
        /// What it is, when it is a managed server or service instance
        /// rather than a worker; `name` then names it whole.
        holder: Option<HolderKind>,
    },
    /// A replacement left no more room than there was, so none is
    /// replaced until the cgroup has been above the headroom again.
    Holding(String),
    /// The workers' own memory cannot make up the shortfall as they last
    /// reported it. Judged again at every check, since reports trail the
    /// cgroup's reading, but warned of once until the cgroup has been
    /// above the headroom.
    Waiting(String),
}

/// The last worker the guard replaced, for status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replaced {
    /// `app@release worker NAME (pid N)`.
    pub worker: String,
    /// When, in Unix milliseconds.
    pub at_unix_ms: u64,
}

/// The memory guard of one cgroup.
#[derive(Debug, Clone)]
pub struct Guard {
    state: State,
    last: Option<Replaced>,
    /// Whether the cgroup was already short, with too little worker
    /// memory to make it up, at the check before: the workers' reports
    /// may not yet show what took the room, so that is warned of only
    /// when a second check finds the same.
    short_before: bool,
}

impl Default for Guard {
    fn default() -> Self {
        Self {
            state: State::Watching,
            last: None,
            short_before: false,
        }
    }
}

impl Guard {
    /// One check: `memory` is the cgroup's reading now, `workers` every
    /// worker in it, `holders` every managed server instance and service
    /// instance, `hosts` what the hosts hold, added up.
    pub fn check(
        &mut self,
        memory: Memory,
        workers: &[Worker],
        holders: &[Holder],
        hosts: u64,
    ) -> Action {
        self.check_at(memory, workers, holders, hosts, Instant::now())
    }

    fn check_at(
        &mut self,
        memory: Memory,
        all: &[Worker],
        holders: &[Holder],
        hosts: u64,
        now: Instant,
    ) -> Action {
        let held = |workers: &[Worker]| held(memory, workers, holders, hosts);
        let left = memory.left();
        let headroom = memory.headroom();
        let (replacing, workers): (Vec<Worker>, Vec<Worker>) =
            all.iter().cloned().partition(|worker| worker.replacing);
        let workers = &workers[..];

        // A replacement in hand is waited for: the next worker is chosen
        // once the old one has gone and its successor has reported. One
        // that left no more room than there was shows that replacing
        // workers does not help.

        if let State::Replacing {
            owner,
            group,
            index,
            name,
            pid,
            left_before,
            since,
            wait,
            successor,
            holder,
        } = &self.state
        {
            let gone = match holder {
                Some(_) => !holders.iter().any(|held| held.pid == *pid),
                None => !workers.iter().any(|worker| worker.pid == *pid),
            };

            let succeeded = !successor
                || workers.iter().any(|worker| {
                    worker.owner == *owner
                        && worker.group == *group
                        && worker.index == *index
                        && worker.size > 0
                });

            // The worker chosen still serves while another is replaced for
            // memory: its host refused, since that replacement is the one
            // at a time (issue 662), and the guard judges again once it
            // has finished.

            if holder.is_none() && !gone && replacing.iter().any(|worker| worker.pid != *pid) {
                self.state = State::Watching;
                return Action::Nothing;
            }

            if !(gone && succeeded) && now.duration_since(*since) < *wait {
                return Action::Nothing;
            }

            if left < headroom && left <= *left_before {
                let what = match holder {
                    Some(_) => format!("{name} was stopped"),
                    None => format!("worker {name} of {owner} was replaced"),
                };

                let warning = format!(
                    "the container is still short of memory after {what}: {} left under \
                     memory.max {}, less than the headroom of {}, no more than before; {}",
                    size(left),
                    size(memory.limit),
                    size(headroom),
                    held(workers)
                );
                self.state = State::Holding(warning.clone());
                return Action::Hold(warning);
            }

            self.state = State::Watching;
        }

        if left >= headroom {
            self.state = State::Watching;
            self.short_before = false;
            return Action::Nothing;
        }

        if matches!(self.state, State::Holding(_)) {
            return Action::Nothing;
        }

        // A worker being replaced for memory, by its own limits or an
        // earlier ask, is the one at a time (issue 662): the next is
        // chosen once its successor has taken its place.

        if !replacing.is_empty() {
            return Action::Nothing;
        }

        // Until a worker or an instance has been measured, as just after
        // a start, there is nothing to judge by.

        let candidates: Vec<&Holder> = holders.iter().filter(|held| !held.stopping).collect();

        if !(workers.is_empty() && candidates.is_empty())
            && workers.iter().all(|worker| worker.size == 0)
            && candidates.iter().all(|held| held.size == 0)
        {
            return Action::Nothing;
        }

        // Issue 1014: the largest of the workers and the instances is
        // acted on, a worker replaced and an instance stopped, each of
        // which can free at most its own memory. A managed server
        // release's only instance in service comes in only when nothing
        // else would make up the shortfall.

        let shortfall = headroom - left;
        let first: u64 = workers.iter().map(|worker| worker.size).sum::<u64>()
            + candidates
                .iter()
                .filter(|held| !held.last)
                .map(|held| held.size)
                .sum::<u64>();
        let all = first
            + candidates
                .iter()
                .filter(|held| held.last)
                .map(|held| held.size)
                .sum::<u64>();

        let with_last = match (first >= shortfall, all >= shortfall) {
            (true, _) => Some(false),
            (false, true) => Some(true),
            (false, false) => None,
        };

        let Some(with_last) = with_last else {
            if matches!(self.state, State::Waiting(_)) {
                return Action::Nothing;
            }

            if !self.short_before {
                self.short_before = true;
                return Action::Nothing;
            }

            let what = match holders.is_empty() {
                true => "replacing workers would not help",
                false => "neither replacing workers nor stopping instances would help",
            };

            let warning = format!(
                "the container is short of memory, {} left under memory.max {}, less than the \
                 headroom of {}, and {what}: {}",
                size(left),
                size(memory.limit),
                size(headroom),
                held(workers)
            );
            self.state = State::Waiting(warning.clone());
            return Action::Hold(warning);
        };

        let largest_worker = workers
            .iter()
            .filter(|worker| worker.size > 0)
            .max_by_key(|worker| worker.size);
        let largest_holder = candidates
            .iter()
            .filter(|held| held.size > 0 && (with_last || !held.last))
            .max_by_key(|held| held.size);
        let short = format!(
            "the container was short of memory, {} left under memory.max {}, less than the \
             headroom of {}",
            size(left),
            size(memory.limit),
            size(headroom)
        );

        if let Some(held) = largest_holder
            .filter(|held| largest_worker.is_none_or(|worker| held.size > worker.size))
        {
            let reason = match held.last {
                true => format!(
                    "{short}; it was the largest holder, {} {}, and its release's only instance \
                     in service, stopped as nothing else would make up the shortfall",
                    held.measure,
                    size(held.size)
                ),
                false => format!(
                    "{short}; it was the largest holder, {} {}",
                    held.measure,
                    size(held.size)
                ),
            };

            self.state = State::Replacing {
                owner: held.owner.clone(),
                group: String::new(),
                index: held.index,
                name: held.describe(),
                pid: held.pid,
                left_before: left,
                since: now,
                wait: REPLACEMENT_WAIT,
                successor: false,
                holder: Some(held.kind),
            };
            self.last = Some(Replaced {
                worker: format!("{} (pid {})", held.describe(), held.pid),
                at_unix_ms: crate::model::now_unix_ms(),
            });

            return Action::Stop {
                kind: held.kind,
                owner: held.owner.clone(),
                index: held.index,
                pid: held.pid,
                size: held.size,
                reason,
            };
        }

        let Some(largest) = largest_worker else {
            return Action::Nothing;
        };

        let reason = format!(
            "{short}; it was the largest worker, {} {}",
            largest.measure,
            size(largest.size)
        );

        self.state = State::Replacing {
            owner: largest.owner.clone(),
            group: largest.group.clone(),
            index: largest.index,
            name: largest.name.clone(),
            pid: largest.pid,
            left_before: left,
            since: now,
            wait: REPLACEMENT_WAIT.max(largest.start_timeout),
            successor: true,
            holder: None,
        };
        self.last = Some(Replaced {
            worker: format!(
                "{} worker {} (pid {})",
                largest.owner, largest.name, largest.pid
            ),
            at_unix_ms: crate::model::now_unix_ms(),
        });

        Action::Replace {
            owner: largest.owner.clone(),
            group: largest.group.clone(),
            index: largest.index,
            pid: largest.pid,
            reason,
        }
    }

    /// The state as `muructl status` names it: `watching`, `replacing`
    /// or `holding`, with what it is doing in words.
    pub fn state(&self) -> (&'static str, String) {
        match &self.state {
            State::Watching => ("watching", String::new()),
            State::Replacing {
                owner,
                name,
                pid,
                successor,
                holder,
                ..
            } => (
                "replacing",
                match (holder, successor) {
                    (Some(_), _) => format!("stopping {name} (pid {pid})"),
                    (None, true) => format!("replacing {owner} worker {name} (pid {pid})"),
                    (None, false) => format!("scaling in by {owner} worker {name} (pid {pid})"),
                },
            ),
            State::Holding(why) | State::Waiting(why) => ("holding", why.clone()),
        }
    }

    /// The worker chosen is not replaced but its group scaled in by it,
    /// so it is done once the worker has gone (issue 623).
    pub fn scaled_in(&mut self) {
        if let State::Replacing { successor, .. } = &mut self.state {
            *successor = false;
        }
    }

    /// The last worker replaced, if any has been.
    pub fn last(&self) -> Option<&Replaced> {
        self.last.as_ref()
    }

    /// Whether the guard is acting: replacing a worker, stopping an
    /// instance or holding off.
    pub fn acting(&self) -> bool {
        !matches!(self.state, State::Watching)
    }
}

/// The limits as read now, what the workers and the hosts hold, and the
/// guard's state, as `muructl status` and `/status` give them.
pub fn report(
    limits: &Limits,
    memory: Option<Memory>,
    workers: u64,
    holders: u64,
    hosts: u64,
    guard: Option<&Guard>,
    throttled: Option<f64>,
) -> muru_proto::admin::v1::CgroupLimits {
    let (state, note) = guard.map_or(("", String::new()), Guard::state);
    let last = guard.and_then(Guard::last);

    muru_proto::admin::v1::CgroupLimits {
        cgroup: limits.dir.display().to_string(),
        cpu_quota: limits
            .cpu_max
            .map_or(0.0, |(quota, period)| quota as f64 / period.max(1) as f64),
        cpus: limits.cpus.map_or(0, |cpus| cpus as u32),
        memory_max: limits.memory_max.unwrap_or(0),
        memory_used: memory.map_or(0, |memory| memory.used),
        memory_left: memory.map_or(0, |memory| memory.left()),
        headroom: limits.headroom().unwrap_or(0),
        workers_memory: workers,
        instances_memory: holders,
        host_memory: hosts,
        guard: if limits.memory_max.is_some() {
            state.to_owned()
        } else {
            String::new()
        },
        guard_note: note,
        last_replaced: last.map(|last| last.worker.clone()).unwrap_or_default(),
        last_replaced_unix_ms: last.map_or(0, |last| last.at_unix_ms),
        cpu_periods: limits.cpu_stat.periods,
        cpu_throttled_periods: limits.cpu_stat.throttled_periods,
        cpu_throttled_us: limits.cpu_stat.throttled_us,
        cpu_usage_us: limits.cpu_stat.usage_us,
        cpu_throttled_share: throttled,
    }
}

/// What holds the memory, for a warning: the workers' own, the managed
/// server and service instances', the hosts', and the rest of the
/// cgroup's.
fn held(memory: Memory, workers: &[Worker], holders: &[Holder], hosts: u64) -> String {
    let own: u64 = workers.iter().map(|worker| worker.size).sum();
    let instances: u64 = holders.iter().map(|holder| holder.size).sum();
    let outside = memory
        .used
        .saturating_sub(own)
        .saturating_sub(instances)
        .saturating_sub(hosts);

    let most = if outside >= hosts && outside >= own && outside >= instances {
        "most of it is outside the workers, the instances and the hosts"
    } else if instances >= hosts && instances >= own {
        "most of it is the managed server and service instances'"
    } else if hosts >= own {
        "most of it is the hosts'"
    } else {
        "most of it is the workers'"
    };

    let instances = match instances {
        0 => String::new(),
        held => format!(", managed server and service instances hold {}", size(held)),
    };

    format!(
        "the workers' own memory comes to {}{instances}, the hosts hold {}, and {} is outside \
         them (muructl, the edge, the page cache and files on memory-backed mounts such as a \
         tmpfs /tmp); {most}; no worker is replaced until the container has been above the \
         headroom again; see {GUIDE}",
        size(own),
        size(hosts),
        size(outside)
    )
}

/// What a configuration asks of the limits, for the warnings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Asked {
    /// The workers of every group, a group with a scaling policy at its
    /// most.
    pub workers: usize,
    /// The groups, the default among them.
    pub groups: usize,
    /// Each group's `hard_limit` times its most workers, added up over
    /// the groups that set one, with how many groups do.
    pub hard_limits: Option<(u64, usize)>,
    /// What the host holds once the application is imported, once known.
    pub host: Option<u64>,
}

impl Asked {
    /// The workers as a line names them: `6 workers over 3 groups`.
    fn workers_text(&self) -> String {
        if self.groups > 1 {
            format!("{} workers over {} groups", self.workers, self.groups)
        } else {
            format!("{} workers", self.workers)
        }
    }
}

/// What holds the CPUs back when it is the quota alone.
const QUOTA: &str = "cpu.max";

/// What is said of `asked` against `limits` that is no warning: more
/// workers than the CPU quota comes to, which can run at once on the
/// node's other CPUs until the quota of a period is used.
pub fn note(limits: &Limits, asked: &Asked) -> Option<String> {
    let (quota, period) = limits.cpu_max?;
    let (cpus, from) = limits.cpus_allowed()?;

    (from == QUOTA && asked.workers > cpus).then(|| {
        format!(
            "{} share the {} cpu.max allows: this shortens response times while the node has idle \
             CPUs, and lowers the most requests a second it can answer; see {CPUS_GUIDE}",
            asked.workers_text(),
            crate::cgroup::cpus_text(quota as f64 / period.max(1) as f64)
        )
    })
}

/// The warnings `asked` gets against `limits`, each with a link to the
/// guide. A warning changes nothing.
pub fn warnings(limits: &Limits, asked: &Asked) -> Vec<String> {
    let mut warnings = Vec::new();

    if let Some((cpus, from)) = limits.cpus_allowed()
        && from != QUOTA
        && asked.workers > cpus
    {
        let noun = if cpus == 1 { "CPU" } else { "CPUs" };

        warnings.push(format!(
            "{} is more than the {cpus} {noun} {from} allows; see {GUIDE}",
            asked.workers_text()
        ));
    }

    let Some(limit) = limits.memory_max else {
        return warnings;
    };

    let headroom = crate::cgroup::headroom(limit);

    // In CPython a worker's share of the host erodes as reference counts
    // are written, until it holds a copy of its own.

    if let Some(host) = asked.host.filter(|host| *host > 0) {
        let needed = host
            .saturating_mul(asked.workers as u64 + 1)
            .saturating_add(headroom);

        if needed > limit {
            let fit = (limit.saturating_sub(headroom) / host).saturating_sub(1);

            let fit = match fit {
                0 => "no worker fits".to_owned(),
                1 => "1 worker fits".to_owned(),
                count => format!("{count} workers fit"),
            };

            let workers = if asked.workers == 1 {
                "1 worker that comes".to_owned()
            } else {
                format!("{} workers that each come", asked.workers)
            };

            warnings.push(format!(
                "the host holds {}, and {workers} to copy it need {} with the headroom, more \
                 than memory.max {}; {fit}; see {GUIDE}",
                size(host),
                size(needed),
                size(limit)
            ));
        }
    }

    if let Some((total, groups)) = asked.hard_limits
        && total > limit
    {
        let whose = if groups == 1 {
            "the hard limit times the most workers comes".to_owned()
        } else {
            format!("the hard limits of {groups} groups, each times its most workers, come")
        };

        warnings.push(format!(
            "{whose} to {}, more than memory.max {}; see {GUIDE}",
            size(total),
            size(limit)
        ));
    }

    warnings
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1 << 20;
    const GB: u64 = 1 << 30;

    fn worker(index: u32, pid: u32, size: u64) -> Worker {
        Worker {
            owner: "shop@r1".to_owned(),
            group: "default".to_owned(),
            index,
            name: index.to_string(),
            pid,
            size,
            measure: "uss",
            replacing: false,
            start_timeout: Duration::from_secs(120),
        }
    }

    fn being_replaced(index: u32, pid: u32) -> Worker {
        Worker {
            replacing: true,
            ..worker(index, pid, 0)
        }
    }

    fn reading(used: u64) -> Memory {
        Memory { limit: GB, used }
    }

    #[test]
    fn with_room_to_spare_nothing_is_done() {
        let mut guard = Guard::default();
        let workers = [worker(0, 10, 300 * MB), worker(1, 11, 280 * MB)];

        assert_eq!(
            guard.check(reading(800 * MB), &workers, &[], 250 * MB),
            Action::Nothing
        );
        assert_eq!(guard.state().0, "watching");
    }

    #[test]
    fn short_of_the_headroom_the_largest_worker_is_replaced_one_at_a_time() {
        let mut guard = Guard::default();
        let start = Instant::now();
        let workers = [worker(0, 10, 330 * MB), worker(1, 11, 280 * MB)];

        let action = guard.check_at(reading(900 * MB), &workers, &[], 250 * MB, start);
        let Action::Replace {
            index, pid, reason, ..
        } = action
        else {
            panic!("expected a replacement, got {action:?}");
        };

        assert_eq!((index, pid), (0, 10));
        assert_eq!(
            reason,
            "the container was short of memory, 124MB left under memory.max 1.0GB, less than \
             the headroom of 128MB; it was the largest worker, uss 330MB"
        );
        assert_eq!(guard.state().0, "replacing");

        // Still short, but the replacement has not finished: no second.

        let replacing = [worker(1, 11, 300 * MB)];
        let later = start + Duration::from_secs(5);
        assert_eq!(
            guard.check_at(reading(950 * MB), &replacing, &[], 250 * MB, later),
            Action::Nothing
        );

        // Its successor has reported: room again, back to watching.

        let replaced = [worker(0, 20, 15 * MB), worker(1, 11, 300 * MB)];
        let later = start + Duration::from_secs(10);
        assert_eq!(
            guard.check_at(reading(600 * MB), &replaced, &[], 250 * MB, later),
            Action::Nothing
        );
        assert_eq!(guard.state().0, "watching");
        assert_eq!(
            guard.last().map(|last| last.worker.as_str()),
            Some("shop@r1 worker 0 (pid 10)")
        );
    }

    #[test]
    fn when_the_workers_cannot_make_up_the_shortfall_it_holds_and_warns_once() {
        let mut guard = Guard::default();

        // 60MB of workers cannot free the 100MB short: something else,
        // a tmpfs say, holds the memory.

        let workers = [worker(0, 10, 30 * MB), worker(1, 11, 30 * MB)];

        // The first check waits for the workers' next reports, which may
        // not yet show what took the room.

        assert_eq!(
            guard.check(reading(GB - 28 * MB), &workers, &[], 100 * MB),
            Action::Nothing
        );
        let action = guard.check(reading(GB - 28 * MB), &workers, &[], 100 * MB);
        let Action::Hold(warning) = action else {
            panic!("expected a hold, got {action:?}");
        };
        assert!(
            warning.contains("replacing workers would not help"),
            "{warning}"
        );
        assert!(
            warning.contains("most of it is outside the workers, the instances and the hosts"),
            "{warning}"
        );
        assert_eq!(guard.state().0, "holding");

        // Still short: no second warning, no replacement.

        assert_eq!(
            guard.check(reading(GB - 20 * MB), &workers, &[], 100 * MB),
            Action::Nothing
        );

        // Back above the headroom, then short again: it acts again.

        assert_eq!(
            guard.check(reading(500 * MB), &workers, &[], 100 * MB),
            Action::Nothing
        );
        assert_eq!(guard.state().0, "watching");
        assert_eq!(
            guard.check(reading(GB - 28 * MB), &workers, &[], 100 * MB),
            Action::Nothing
        );
        assert!(matches!(
            guard.check(reading(GB - 28 * MB), &workers, &[], 100 * MB),
            Action::Hold(_)
        ));
    }

    #[test]
    fn a_worker_whose_report_trails_the_reading_is_replaced_once_it_reports() {
        let mut guard = Guard::default();

        // The cgroup already holds the 400MB a worker took, but the
        // worker last reported 4MB: no verdict yet.

        let stale = [worker(0, 10, 4 * MB)];
        assert_eq!(
            guard.check(reading(GB - 75 * MB), &stale, &[], 33 * MB),
            Action::Nothing
        );

        // Its next report shows it: it is replaced, with no warning.

        let fresh = [worker(0, 10, 404 * MB)];
        assert!(matches!(
            guard.check(reading(GB - 75 * MB), &fresh, &[], 33 * MB),
            Action::Replace { index: 0, .. }
        ));

        // Had it warned, a later report that shows the room taken still
        // gets the worker replaced.

        let mut guard = Guard::default();
        assert_eq!(
            guard.check(reading(GB - 75 * MB), &stale, &[], 33 * MB),
            Action::Nothing
        );
        assert!(matches!(
            guard.check(reading(GB - 75 * MB), &stale, &[], 33 * MB),
            Action::Hold(_)
        ));
        assert!(matches!(
            guard.check(reading(GB - 75 * MB), &fresh, &[], 33 * MB),
            Action::Replace { index: 0, .. }
        ));
    }

    #[test]
    fn a_replacement_that_leaves_no_more_room_stops_the_guard() {
        let mut guard = Guard::default();
        let start = Instant::now();
        let workers = [worker(0, 10, 200 * MB), worker(1, 11, 100 * MB)];

        assert!(matches!(
            guard.check_at(reading(950 * MB), &workers, &[], 300 * MB, start),
            Action::Replace { .. }
        ));

        // The successor is ready, and the cgroup is shorter than before.

        let replaced = [worker(0, 20, 15 * MB), worker(1, 11, 100 * MB)];
        let action = guard.check_at(
            reading(960 * MB),
            &replaced,
            &[],
            300 * MB,
            start + Duration::from_secs(10),
        );
        let Action::Hold(warning) = action else {
            panic!("expected a hold, got {action:?}");
        };
        assert!(
            warning.contains("still short of memory after worker 0"),
            "{warning}"
        );
    }

    #[test]
    fn a_replacement_that_never_finishes_is_not_waited_for_forever() {
        let mut guard = Guard::default();
        let start = Instant::now();
        let workers = [worker(0, 10, 330 * MB), worker(1, 11, 280 * MB)];

        assert!(matches!(
            guard.check_at(reading(900 * MB), &workers, &[], 250 * MB, start),
            Action::Replace { .. }
        ));

        // Its successor never reports, but the old worker has gone and
        // the room came back.

        let gone = [worker(1, 11, 280 * MB)];
        let action = guard.check_at(
            reading(600 * MB),
            &gone,
            &[],
            250 * MB,
            start + REPLACEMENT_WAIT,
        );
        assert_eq!(action, Action::Nothing);
        assert_eq!(guard.state().0, "watching");
    }

    #[test]
    fn a_replacement_is_waited_for_as_long_as_its_group_may_take_to_start() {
        // Issue 1137: a group whose start timeout is longer than the
        // guard's own wait has its successor waited for that long.

        let mut guard = Guard::default();
        let start = Instant::now();
        let slow = |index, pid, size| Worker {
            start_timeout: Duration::from_secs(300),
            ..worker(index, pid, size)
        };
        let workers = [slow(0, 10, 330 * MB), slow(1, 11, 280 * MB)];

        assert!(matches!(
            guard.check_at(reading(900 * MB), &workers, &[], 250 * MB, start),
            Action::Replace { index: 0, .. }
        ));

        // Past the guard's own wait, the successor is still starting.

        let gone = [slow(1, 11, 280 * MB)];
        let at = |seconds| start + Duration::from_secs(seconds);
        guard.check_at(reading(600 * MB), &gone, &[], 250 * MB, at(200));
        assert_eq!(guard.state().0, "replacing");

        // Past its group's start timeout, the guard judges again.

        guard.check_at(reading(600 * MB), &gone, &[], 250 * MB, at(300));
        assert_eq!(guard.state().0, "watching");
    }

    #[test]
    fn a_worker_being_replaced_for_memory_is_the_one_at_a_time() {
        let mut guard = Guard::default();

        // Worker 1 is being replaced for its hard limit: no second.

        let workers = [worker(0, 10, 379 * MB), being_replaced(1, 11)];
        assert_eq!(
            guard.check(reading(GB - 122 * MB), &workers, &[], 100 * MB),
            Action::Nothing
        );
        assert_eq!(guard.state().0, "watching");

        // Its successor has taken its place: the guard acts again.

        let replaced = [worker(0, 10, 379 * MB), worker(1, 20, 15 * MB)];
        assert!(matches!(
            guard.check(reading(GB - 122 * MB), &replaced, &[], 100 * MB),
            Action::Replace { index: 0, .. }
        ));
    }

    #[test]
    fn a_choice_the_host_refused_is_dropped() {
        let mut guard = Guard::default();
        let start = Instant::now();
        let workers = [worker(0, 10, 379 * MB), worker(1, 11, 300 * MB)];

        assert!(matches!(
            guard.check_at(reading(GB - 122 * MB), &workers, &[], 100 * MB, start),
            Action::Replace { index: 0, .. }
        ));

        // Worker 1 went over its hard limit at the same check, so the
        // host refused: worker 0 still serves.

        let refused = [worker(0, 10, 379 * MB), being_replaced(1, 11)];
        let later = start + Duration::from_secs(5);
        assert_eq!(
            guard.check_at(reading(GB - 122 * MB), &refused, &[], 100 * MB, later),
            Action::Nothing
        );
        assert_eq!(guard.state().0, "watching");
    }

    #[test]
    fn a_worker_scaled_in_rather_than_replaced_is_done_once_it_has_gone() {
        let mut guard = Guard::default();
        let start = Instant::now();
        let workers = [worker(0, 10, 330 * MB), worker(1, 11, 280 * MB)];

        assert!(matches!(
            guard.check_at(reading(900 * MB), &workers, &[], 250 * MB, start),
            Action::Replace { .. }
        ));
        guard.scaled_in();
        assert!(
            guard
                .state()
                .1
                .starts_with("scaling in by shop@r1 worker 0")
        );

        // No successor comes: the worker gone and the room back is enough.

        let gone = [worker(1, 11, 280 * MB)];
        let later = start + Duration::from_secs(5);
        assert_eq!(
            guard.check_at(reading(570 * MB), &gone, &[], 250 * MB, later),
            Action::Nothing
        );
        assert_eq!(guard.state().0, "watching");
    }

    fn holder(kind: HolderKind, owner: &str, pid: u32, size: u64, last: bool) -> Holder {
        Holder {
            kind,
            owner: owner.to_owned(),
            index: 0,
            pid,
            size,
            measure: "pss",
            last,
            stopping: false,
        }
    }

    // Issue 1014: the largest holder of either kind is acted on, an
    // instance stopped as a worker is replaced, one at a time.

    #[test]
    fn the_largest_holder_is_stopped_when_it_is_a_server_or_a_service() {
        let mut guard = Guard::default();
        let start = Instant::now();
        let workers = [worker(0, 10, 100 * MB), worker(1, 11, 80 * MB)];
        let holders = [
            holder(HolderKind::Service, "redis", 30, 400 * MB, false),
            holder(HolderKind::Server, "api@r2", 40, 300 * MB, false),
        ];

        let action = guard.check_at(reading(GB - 50 * MB), &workers, &holders, 100 * MB, start);
        let Action::Stop {
            kind,
            owner,
            pid,
            size: held,
            reason,
            ..
        } = action
        else {
            panic!("expected a stop, got {action:?}");
        };

        assert_eq!(
            (kind, owner.as_str(), pid, held),
            (HolderKind::Service, "redis", 30, 400 * MB)
        );
        assert!(
            reason.ends_with("it was the largest holder, pss 400MB"),
            "{reason}"
        );
        assert_eq!(
            guard.state(),
            (
                "replacing",
                "stopping service redis instance 0 (pid 30)".to_owned()
            )
        );

        // Nothing more while it stops; once its process has gone, with room
        // again, back to watching.

        let later = start + Duration::from_secs(5);
        assert_eq!(
            guard.check_at(reading(GB - 60 * MB), &workers, &holders, 100 * MB, later),
            Action::Nothing
        );
        let gone = [holders[1].clone()];
        assert_eq!(
            guard.check_at(reading(600 * MB), &workers, &gone, 100 * MB, later),
            Action::Nothing
        );
        assert_eq!(guard.state().0, "watching");
        assert_eq!(
            guard.last().map(|last| last.worker.as_str()),
            Some("service redis instance 0 (pid 30)")
        );

        // A worker larger than every instance is replaced as before.

        let mut guard = Guard::default();
        let small = [holder(HolderKind::Service, "redis", 30, 50 * MB, false)];
        assert!(matches!(
            guard.check(reading(GB - 50 * MB), &workers, &small, 100 * MB),
            Action::Replace { index: 0, .. }
        ));
    }

    #[test]
    fn a_servers_only_instance_in_service_is_stopped_last() {
        let mut guard = Guard::default();
        let workers = [worker(0, 10, 100 * MB), worker(1, 11, 80 * MB)];
        let only = [holder(HolderKind::Server, "api@r2", 40, 600 * MB, true)];

        // 78MB short: the workers can make it up, so the largest of them
        // is replaced, though the instance holds more.

        assert!(matches!(
            guard.check(reading(GB - 50 * MB), &workers, &only, 100 * MB),
            Action::Replace { index: 0, .. }
        ));

        // With smaller workers only the instance can, and it is stopped,
        // saying why.

        let mut guard = Guard::default();
        let workers = [worker(0, 10, 30 * MB), worker(1, 11, 20 * MB)];
        let action = guard.check(reading(GB - 50 * MB), &workers, &only, 100 * MB);
        let Action::Stop { pid, reason, .. } = action else {
            panic!("expected a stop, got {action:?}");
        };
        assert_eq!(pid, 40);
        assert!(
            reason.contains("its release's only instance in service, stopped as nothing else"),
            "{reason}"
        );

        // One already being stopped is left out, and nothing else would
        // help: a warning, at the second check.

        let mut guard = Guard::default();
        let stopping = [Holder {
            stopping: true,
            ..only[0].clone()
        }];
        let short = reading(GB - 50 * MB);
        assert_eq!(
            guard.check(short, &workers, &stopping, 100 * MB),
            Action::Nothing
        );
        let action = guard.check(short, &workers, &stopping, 100 * MB);
        let Action::Hold(warning) = action else {
            panic!("expected a hold, got {action:?}");
        };
        assert!(
            warning.contains("neither replacing workers nor stopping instances would help"),
            "{warning}"
        );
        assert!(
            warning.contains("managed server and service instances hold 600MB"),
            "{warning}"
        );
    }

    #[test]
    fn nothing_is_judged_before_a_worker_has_reported() {
        let mut guard = Guard::default();
        let unmeasured = [worker(0, 10, 0), worker(1, 11, 0)];

        assert_eq!(
            guard.check(reading(GB - 50 * MB), &unmeasured, &[], 0),
            Action::Nothing
        );
        assert_eq!(guard.state().0, "watching");
    }

    fn limits(cpu_max: Option<(u64, u64)>, memory_max: Option<u64>) -> Limits {
        Limits {
            dir: "/sys/fs/cgroup".into(),
            cpu_max,
            cpus: None,
            memory_max,
            cpu_stat: Default::default(),
        }
    }

    #[test]
    fn more_workers_than_cpus_is_a_note_under_a_quota_and_a_warning_when_there_are_no_more() {
        let asked = Asked {
            workers: 6,
            groups: 3,
            ..Asked::default()
        };
        let quota = limits(Some((150_000, 100_000)), None);
        assert_eq!(
            note(&quota, &asked),
            Some(format!(
                "6 workers over 3 groups share the 1.5 CPUs cpu.max allows: this shortens \
                 response times while the node has idle CPUs, and lowers the most requests a \
                 second it can answer; see {CPUS_GUIDE}"
            ))
        );
        assert!(warnings(&quota, &asked).is_empty());

        // The cgroup may run on no more CPUs than the quota: none to
        // borrow.

        let held = Limits {
            cpus: Some(2),
            ..quota.clone()
        };
        assert_eq!(note(&held, &asked), None);
        assert_eq!(
            warnings(&held, &asked),
            [format!(
                "6 workers over 3 groups is more than the 2 CPUs cpuset.cpus.effective allows; \
                 see {GUIDE}"
            )]
        );

        let asked = Asked {
            workers: 2,
            groups: 1,
            ..Asked::default()
        };

        for limits in [quota, held, limits(None, None)] {
            assert_eq!(note(&limits, &asked), None);
            assert!(warnings(&limits, &asked).is_empty());
        }
    }

    #[test]
    fn a_preload_that_would_not_fit_when_copied_is_a_warning() {
        let asked = Asked {
            workers: 3,
            groups: 1,
            host: Some(250 * MB),
            ..Asked::default()
        };
        assert_eq!(
            warnings(&limits(None, Some(GB)), &asked),
            [format!(
                "the host holds 250MB, and 3 workers that each come to copy it need 1.1GB with \
                 the headroom, more than memory.max 1.0GB; 2 workers fit; see {GUIDE}"
            )]
        );

        let asked = Asked {
            workers: 2,
            ..asked
        };
        assert!(warnings(&limits(None, Some(GB)), &asked).is_empty());
    }

    #[test]
    fn hard_limits_over_the_limit_are_a_warning() {
        let asked = Asked {
            workers: 4,
            groups: 2,
            hard_limits: Some((1200 * MB, 2)),
            ..Asked::default()
        };
        assert_eq!(
            warnings(&limits(None, Some(GB)), &asked),
            [format!(
                "the hard limits of 2 groups, each times its most workers, come to 1.2GB, more \
                 than memory.max 1.0GB; see {GUIDE}"
            )]
        );
    }
}
