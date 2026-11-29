//! The memory of managed server instances and service instances
//! (design specification sections 7.7, 9.9 and 9.17, issues 996 and
//! 1008). Whoever supervises them, the daemon or `muructl serve`,
//! measures every instance's process group at once every
//! [`INTERVAL`]: the proportional set size of each process in it, added
//! up, on Linux, and the resident size on macOS, which gives no
//! proportional one. The group is measured, not the leader alone, since
//! a server's own workers are in it, and the proportional size rather
//! than the unique one, since what those workers share with each other
//! would be left out of a unique size.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// How often the instances are measured: the default `check_interval`
/// of a worker's memory policy.
pub const INTERVAL: Duration = Duration::from_secs(5);

/// The measure the sizes are in: `pss` on Linux, `rss` elsewhere.
pub const MEASURE: &str = crate::processes::GROUP_MEASURE;

/// What one instance's process group held when it was last measured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Measured {
    /// The process measured, which leads the group.
    pub pid: u32,
    /// Bytes, by [`MEASURE`].
    pub size: u64,
}

/// Measure the process groups that `pids` lead, one reading of the
/// system for them all.
pub fn measure(pids: &[u32]) -> HashMap<u32, u64> {
    crate::processes::group_memory(pids)
}

/// Take a reading for an instance whose process, if it has one, has
/// `pid`: its size, or none for an instance with no process or a group
/// the reading left out.
pub fn take(pid: Option<u32>, sizes: &HashMap<u32, u64>) -> Option<Measured> {
    let pid = pid?;
    sizes.get(&pid).map(|size| Measured { pid, size: *size })
}

/// What an instance holds now, from its last reading: none when it has
/// no process or its process has not been measured.
pub fn current(measured: Option<Measured>, pid: Option<u32>) -> Option<u64> {
    measured
        .filter(|measured| Some(measured.pid) == pid)
        .map(|measured| measured.size)
}

/// The limits an instance's process group is held to (issue 1014): a
/// worker's, but `reclaim_first`, which needs the runtime's help.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Over this for `soft_for`, the instance is stopped.
    pub soft_limit: Option<u64>,
    /// How long an instance may stay over the soft limit.
    pub soft_for: Duration,
    /// Over this the instance is stopped at once.
    pub hard_limit: Option<u64>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            soft_limit: None,
            soft_for: DEFAULT_SOFT_FOR,
            hard_limit: None,
        }
    }
}

/// How long an instance may stay over its soft limit when its table does
/// not say: a worker's default.
pub const DEFAULT_SOFT_FOR: Duration = Duration::from_secs(120);

impl Limits {
    /// The limits a service's `memory` table sets, which its checks have
    /// passed: a value that does not parse is left off.
    pub fn of(table: Option<&muru_config::InstanceMemory>) -> Self {
        let Some(table) = table else {
            return Self::default();
        };

        let size = |text: &Option<String>| {
            text.as_deref()
                .and_then(|text| muru_config::parse_size(text).ok())
        };

        Self {
            soft_limit: size(&table.soft_limit),
            soft_for: table
                .soft_for
                .as_deref()
                .and_then(|text| muru_config::parse_duration(text).ok())
                .unwrap_or(DEFAULT_SOFT_FOR),
            hard_limit: size(&table.hard_limit),
        }
    }

    /// What the node's budget counts an instance at: its hard limit,
    /// else what it measures, else its soft limit, else nothing until it
    /// has been measured.
    pub fn budget_size(&self, measured: Option<u64>) -> u64 {
        self.hard_limit
            .or(measured)
            .or(self.soft_limit)
            .unwrap_or(0)
    }
}

/// Why an instance is stopped for memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Over {
    /// Its process group holds more than its hard limit.
    Hard {
        /// What it holds.
        size: u64,
        /// The limit.
        limit: u64,
    },
    /// It has held more than its soft limit for `soft_for`.
    Soft {
        /// What it holds.
        size: u64,
        /// The limit.
        limit: u64,
        /// How long it may stay over.
        soft_for: Duration,
    },
    /// The memory guard chose it, the cgroup being short.
    Container {
        /// What it holds.
        size: u64,
        /// The guard's reason, which says what the cgroup had left.
        reason: String,
    },
}

impl Over {
    /// The reason as the metric of memory stops labels it: `hard_limit`,
    /// `soft_limit` or `container_memory`.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Hard { .. } => "hard_limit",
            Self::Soft { .. } => "soft_limit",
            Self::Container { .. } => "container_memory",
        }
    }

    /// What the instance with `index` did, for the event of the stop.
    pub fn event(&self, index: u32) -> String {
        match self {
            Self::Hard { size, limit } => format!(
                "instance {index} is stopped for memory: its process group holds {MEASURE} {}, \
                 over its hard limit of {}",
                format_size(*size),
                format_size(*limit)
            ),
            Self::Soft {
                size,
                limit,
                soft_for,
            } => format!(
                "instance {index} is stopped for memory: its process group has held more than \
                 its soft limit of {} for {}, {MEASURE} {} now",
                format_size(*limit),
                muru_config::format_duration(*soft_for),
                format_size(*size)
            ),
            Self::Container { reason, .. } => {
                format!("instance {index} is stopped for memory: {reason}")
            }
        }
    }

    /// What the instance did, as its exit says it: "went over its hard
    /// limit of 200MB (pss 230MB)", followed by "and was stopped".
    pub fn failure(&self) -> String {
        match self {
            Self::Hard { size, limit } => format!(
                "went over its hard limit of {} ({MEASURE} {})",
                format_size(*limit),
                format_size(*size)
            ),
            Self::Soft {
                size,
                limit,
                soft_for,
            } => format!(
                "stayed over its soft limit of {} for {} ({MEASURE} {})",
                format_size(*limit),
                muru_config::format_duration(*soft_for),
                format_size(*size)
            ),
            Self::Container { size, .. } => format!(
                "held the most memory while the container was short of it ({MEASURE} {})",
                format_size(*size)
            ),
        }
    }
}

fn format_size(bytes: u64) -> String {
    muru_config::format_size_approx(bytes)
}

/// One instance's measures against its limits: the last reading, and
/// since when it has been over its soft limit.
#[derive(Debug, Clone, Default)]
pub struct Watch {
    measured: Option<Measured>,
    over_soft_since: Option<Instant>,
}

impl Watch {
    /// Take a reading for an instance whose process, if it has one, has
    /// `pid`, and judge it against `limits` unless it is already being
    /// stopped: what it is over, when it is to be stopped for it.
    pub fn take(
        &mut self,
        pid: Option<u32>,
        sizes: &HashMap<u32, u64>,
        limits: &Limits,
        stopping: bool,
        now: Instant,
    ) -> Option<Over> {
        let reading = take(pid, sizes);

        // A process of its own starts the soft limit's time over.

        if reading.map(|reading| reading.pid) != self.measured.map(|measured| measured.pid) {
            self.over_soft_since = None;
        }

        self.measured = reading;
        let size = reading?.size;

        if stopping {
            return None;
        }

        if let Some(limit) = limits.hard_limit.filter(|limit| size > *limit) {
            self.over_soft_since = None;
            return Some(Over::Hard { size, limit });
        }

        let Some(limit) = limits.soft_limit.filter(|limit| size > *limit) else {
            self.over_soft_since = None;
            return None;
        };

        let since = *self.over_soft_since.get_or_insert(now);

        if now.saturating_duration_since(since) < limits.soft_for {
            return None;
        }

        self.over_soft_since = None;

        Some(Over::Soft {
            size,
            limit,
            soft_for: limits.soft_for,
        })
    }

    /// What the instance holds now: none when it has no process, `pid`
    /// being none, or its process has not been measured.
    pub fn current(&self, pid: Option<u32>) -> Option<u64> {
        current(self.measured, pid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1 << 20;

    #[test]
    fn an_instance_is_over_its_hard_limit_at_once_and_its_soft_limit_after_soft_for() {
        let limits = Limits {
            soft_limit: Some(100 * MB),
            soft_for: Duration::from_secs(10),
            hard_limit: Some(200 * MB),
        };
        let start = Instant::now();
        let mut watch = Watch::default();
        let sizes = |size: u64| HashMap::from([(7, size)]);

        // Under both, nothing; over the soft limit, nothing until it has
        // been over for soft_for.

        assert_eq!(
            watch.take(Some(7), &sizes(90 * MB), &limits, false, start),
            None
        );
        assert_eq!(
            watch.take(Some(7), &sizes(150 * MB), &limits, false, start),
            None
        );
        let later = start + Duration::from_secs(5);
        assert_eq!(
            watch.take(Some(7), &sizes(150 * MB), &limits, false, later),
            None
        );
        let later = start + Duration::from_secs(10);
        let over = watch.take(Some(7), &sizes(160 * MB), &limits, false, later);
        assert_eq!(
            over,
            Some(Over::Soft {
                size: 160 * MB,
                limit: 100 * MB,
                soft_for: Duration::from_secs(10)
            })
        );
        assert_eq!(over.as_ref().map(Over::label), Some("soft_limit"));

        // Back under clears the time; one being stopped is not judged.

        assert_eq!(
            watch.take(Some(7), &sizes(90 * MB), &limits, false, later),
            None
        );
        assert_eq!(
            watch.take(Some(7), &sizes(300 * MB), &limits, true, later),
            None
        );
        assert_eq!(watch.current(Some(7)), Some(300 * MB));
        assert_eq!(watch.current(Some(8)), None);

        // Over the hard limit is at once.

        let over = watch.take(Some(7), &sizes(300 * MB), &limits, false, later);
        assert_eq!(
            over.as_ref().map(Over::failure).as_deref(),
            Some(format!("went over its hard limit of 200MB ({MEASURE} 300MB)").as_str())
        );

        // A new process starts the soft limit's time over.

        let mut watch = Watch::default();
        watch.take(Some(7), &sizes(150 * MB), &limits, false, start);
        let later = start + Duration::from_secs(20);
        assert_eq!(
            watch.take(
                Some(9),
                &HashMap::from([(9, 150 * MB)]),
                &limits,
                false,
                later
            ),
            None
        );
    }

    #[test]
    fn the_budget_counts_the_hard_limit_then_the_measure_then_the_soft_limit() {
        let both = Limits {
            soft_limit: Some(100 * MB),
            hard_limit: Some(200 * MB),
            ..Limits::default()
        };
        assert_eq!(both.budget_size(Some(150 * MB)), 200 * MB);

        let soft = Limits {
            soft_limit: Some(100 * MB),
            ..Limits::default()
        };
        assert_eq!(soft.budget_size(Some(150 * MB)), 150 * MB);
        assert_eq!(soft.budget_size(None), 100 * MB);
        assert_eq!(Limits::default().budget_size(None), 0);

        let table = muru_config::InstanceMemory {
            soft_limit: Some("800MB".to_owned()),
            soft_for: None,
            hard_limit: Some("1GB".to_owned()),
        };
        let limits = Limits::of(Some(&table));
        assert_eq!(limits.soft_limit, Some(800 * MB));
        assert_eq!(limits.hard_limit, Some(1024 * MB));
        assert_eq!(limits.soft_for, DEFAULT_SOFT_FOR);
    }
}
