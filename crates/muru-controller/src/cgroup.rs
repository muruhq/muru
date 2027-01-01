//! A cgroup v2's limits (design specification sections 7.7 and 13.9):
//! the CPU quota and CPUs, reported and warned against, and the memory
//! limit, which the memory guard watches. They are read from the
//! process's own cgroup, which in a container with its own cgroup
//! namespace is the root of the mount, and read again whenever they are
//! used, since `docker update` and an in-place pod resize rewrite them.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use muru_config::format_size_approx as size;

/// Where cgroup v2 is mounted.
const MOUNT: &str = "/sys/fs/cgroup";

/// What is kept free under the memory limit for muructl, the edge and
/// the page cache: this share of it, and at least `HEADROOM_MIN`.
const HEADROOM_PERCENT: u64 = 10;

const HEADROOM_MIN: u64 = 128 * 1024 * 1024;

/// Where the containers guide explains the limits, for the warnings.
pub const GUIDE: &str = "https://docs.muruhq.dev/en/latest/howto/containers.html#container-limits";

/// Where it says what more workers than CPUs do.
pub const CPUS_GUIDE: &str =
    "https://docs.muruhq.dev/en/latest/howto/containers.html#more-workers-than-cpus";

/// The limits of one cgroup, each absent when it is not set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// The cgroup's directory.
    pub dir: PathBuf,
    /// The quota and period of `cpu.max`, in microseconds.
    pub cpu_max: Option<(u64, u64)>,
    /// The CPUs of `cpuset.cpus.effective`.
    pub cpus: Option<usize>,
    /// `memory.max`, in bytes.
    pub memory_max: Option<u64>,
    /// The counters of `cpu.stat`, each 0 when the file cannot be read
    /// or does not have it.
    pub cpu_stat: CpuStat,
}

/// A cgroup's CPU counters, from `cpu.stat` (section 11.1): what it has
/// used, and how often its quota stopped it. The throttling counters
/// are there only while the cgroup has a quota in `cpu.max`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CpuStat {
    /// `nr_periods`: the enforcement periods that have passed with the
    /// cgroup runnable.
    pub periods: u64,
    /// `nr_throttled`: the periods in which the cgroup used its whole
    /// quota and was stopped until the next.
    pub throttled_periods: u64,
    /// `throttled_usec`: how long it has been stopped for, in
    /// microseconds.
    pub throttled_us: u64,
    /// `usage_usec`: the CPU time it has used, in microseconds.
    pub usage_us: u64,
}

impl CpuStat {
    /// The counters of the text of a `cpu.stat`, a name and a number on
    /// each line; a counter the text does not have is 0.
    pub fn parse(text: &str) -> Self {
        let mut stat = Self::default();

        for line in text.lines() {
            let mut fields = line.split_whitespace();
            let (Some(name), Some(value)) = (fields.next(), fields.next()) else {
                continue;
            };
            let Ok(value) = value.parse::<u64>() else {
                continue;
            };

            match name {
                "nr_periods" => stat.periods = value,
                "nr_throttled" => stat.throttled_periods = value,
                "throttled_usec" => stat.throttled_us = value,
                "usage_usec" => stat.usage_us = value,
                _ => {}
            }
        }

        stat
    }

    /// The share of the periods between `before` and this reading in
    /// which the cgroup was throttled, from 0 to 1. None when no period
    /// passed between the two, as without a quota, or when the counters
    /// went back, as after the cgroup was made again.
    pub fn throttled_share_since(&self, before: &Self) -> Option<f64> {
        let periods = self.periods.checked_sub(before.periods)?;
        let throttled = self
            .throttled_periods
            .checked_sub(before.throttled_periods)?;

        (periods > 0).then(|| (throttled as f64 / periods as f64).min(1.0))
    }
}

/// How far back the throttled share that `muructl status` shows and
/// the scaling diagnosis reads looks.
const THROTTLING_WINDOW: Duration = Duration::from_secs(60);

/// The share of throttled periods at or over which `muructl doctor`
/// warns and the scaling diagnosis names the quota.
pub const THROTTLED_SHARE: f64 = 0.05;

/// A cgroup's `cpu.stat` readings over the last minute, a second apart
/// or more, for the share of its periods in which it was throttled.
#[derive(Debug, Default)]
pub struct Throttling {
    readings: VecDeque<(Instant, CpuStat)>,
}

impl Throttling {
    /// Take a reading made at `now`, and give the share of the periods
    /// in which the cgroup was throttled between the oldest reading of
    /// the last minute and this one. None until there are two readings
    /// with a period between them, and so always without a quota.
    pub fn record(&mut self, now: Instant, stat: CpuStat) -> Option<f64> {
        // Counters that went back are another cgroup's, or the same one
        // made again: what was read before says nothing of it.

        if self
            .readings
            .back()
            .is_some_and(|(_, last)| stat.periods < last.periods)
        {
            self.readings.clear();
        }

        // The oldest kept is the latest that is a minute old, so the
        // share is over a minute once there is a minute of readings.

        while self.readings.len() > 1
            && now.saturating_duration_since(self.readings[1].0) >= THROTTLING_WINDOW
        {
            self.readings.pop_front();
        }

        let share = self
            .readings
            .front()
            .and_then(|(_, oldest)| stat.throttled_share_since(oldest));

        if self
            .readings
            .back()
            .is_none_or(|(at, _)| now.saturating_duration_since(*at) >= Duration::from_secs(1))
        {
            self.readings.push_back((now, stat));
        }

        share
    }
}

impl Limits {
    /// This process's cgroup v2 limits, or none where there is no cgroup
    /// v2 (macOS, cgroup v1).
    pub fn read() -> Option<Self> {
        let membership = std::fs::read_to_string("/proc/self/cgroup").ok()?;
        Self::read_from(Path::new(MOUNT), &membership)
    }

    /// The cgroup v2 limits of another process, by its pid, or none
    /// where its membership cannot be read.
    pub fn read_of(pid: u32) -> Option<Self> {
        let membership = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
        Self::read_from(Path::new(MOUNT), &membership)
    }

    /// The limits of the cgroup `membership` (the text of
    /// `/proc/self/cgroup`) names under `mount`. A path the mount does not
    /// hold, as when the container shares the host's cgroup namespace, is
    /// read as the mount's root, which is then the container's.
    pub fn read_from(mount: &Path, membership: &str) -> Option<Self> {
        let path = membership
            .lines()
            .find_map(|line| line.strip_prefix("0::"))?
            .trim_start_matches('/');
        let nested = mount.join(path);

        let dir = if nested.join("cgroup.controllers").is_file() {
            nested
        } else if mount.join("cgroup.controllers").is_file() {
            mount.to_path_buf()
        } else {
            return None;
        };

        Some(Self::read_dir(dir))
    }

    /// The limits as the files of `dir` give them now.
    pub fn read_dir(dir: PathBuf) -> Self {
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).ok();

        Self {
            cpu_max: read("cpu.max").and_then(|text| parse_cpu_max(&text)),
            cpus: read("cpuset.cpus.effective").and_then(|text| count_cpus(&text)),
            memory_max: read("memory.max").and_then(|text| text.trim().parse().ok()),
            cpu_stat: read("cpu.stat")
                .map(|text| CpuStat::parse(&text))
                .unwrap_or_default(),
            dir,
        }
    }

    /// The same cgroup's limits read again.
    pub fn again(&self) -> Self {
        Self::read_dir(self.dir.clone())
    }

    /// The CPUs the quota allows, rounded up and held to the CPUs the
    /// cgroup may run on, with the file that holds it back: the CPUs'
    /// when there are no more of them than the quota allows, as there is
    /// then none to borrow. None without a quota.
    pub fn cpus_allowed(&self) -> Option<(usize, &'static str)> {
        let (quota, period) = self.cpu_max?;
        let count = usize::try_from(quota.div_ceil(period.max(1)))
            .unwrap_or(usize::MAX)
            .max(1);

        match self.cpus {
            Some(cpus) if cpus <= count => Some((cpus, "cpuset.cpus.effective")),
            _ => Some((count, "cpu.max")),
        }
    }

    /// The headroom kept under `memory.max`, without a limit none.
    pub fn headroom(&self) -> Option<u64> {
        self.memory_max.map(headroom)
    }

    /// The limits in a line: `2 CPUs from cpu.max 200000 100000,
    /// memory.max 1.0GB with 128MB of headroom`.
    pub fn describe(&self) -> String {
        let cpu = match (self.cpu_max, self.cpus) {
            (Some((quota, period)), _) => format!(
                "{} from cpu.max {quota} {period}",
                cpus_text(quota as f64 / period.max(1) as f64)
            ),
            (None, Some(cpus)) => format!(
                "no CPU quota, {} from cpuset.cpus.effective",
                cpus_text(cpus as f64)
            ),
            (None, None) => "no CPU quota".to_owned(),
        };

        let memory = match self.memory_max {
            Some(limit) => format!(
                "memory.max {} with {} of headroom",
                size(limit),
                size(headroom(limit))
            ),
            None => "no memory.max".to_owned(),
        };

        format!("{cpu}, {memory}")
    }

    /// What changed since `before`, a phrase for each limit, such as
    /// `memory.max from 1.0GB to 2.0GB`.
    pub fn changes(&self, before: &Self) -> Vec<String> {
        let mut changes = Vec::new();

        if self.cpu_max != before.cpu_max {
            let text = |cpu_max: Option<(u64, u64)>| match cpu_max {
                Some((quota, period)) => format!("{quota} {period}"),
                None => "max".to_owned(),
            };
            changes.push(format!(
                "cpu.max from {} to {}",
                text(before.cpu_max),
                text(self.cpu_max)
            ));
        }

        if self.cpus != before.cpus {
            let text = |cpus: Option<usize>| cpus.map_or_else(|| "none".to_owned(), cpus_text_int);
            changes.push(format!(
                "cpuset.cpus.effective from {} to {}",
                text(before.cpus),
                text(self.cpus)
            ));
        }

        if self.memory_max != before.memory_max {
            let text = |limit: Option<u64>| limit.map_or_else(|| "max".to_owned(), size);
            changes.push(format!(
                "memory.max from {} to {}",
                text(before.memory_max),
                text(self.memory_max)
            ));
        }

        changes
    }

    /// What the cgroup uses of its memory limit now, without a limit
    /// none.
    pub fn memory(&self) -> Option<Memory> {
        let limit = self.memory_max?;
        let used = memory_used(&self.dir)?;
        Some(Memory { limit, used })
    }
}

/// The headroom kept under a memory limit: 10 % of it, at least 128 MiB.
pub fn headroom(limit: u64) -> u64 {
    (limit / 100 * HEADROOM_PERCENT).max(HEADROOM_MIN)
}

/// A cgroup's memory limit and what it uses of it, inactive file pages
/// counted as free, since the kernel reclaims those before it kills
/// anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Memory {
    /// `memory.max`.
    pub limit: u64,
    /// `memory.current` less `inactive_file` of `memory.stat`.
    pub used: u64,
}

impl Memory {
    /// What is left under the limit.
    pub fn left(&self) -> u64 {
        self.limit.saturating_sub(self.used)
    }

    /// The headroom kept under the limit.
    pub fn headroom(&self) -> u64 {
        headroom(self.limit)
    }
}

/// What the cgroup at `dir` uses of memory, inactive file pages left
/// out.
pub fn memory_used(dir: &Path) -> Option<u64> {
    let current: u64 = std::fs::read_to_string(dir.join("memory.current"))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let inactive = std::fs::read_to_string(dir.join("memory.stat"))
        .ok()
        .and_then(|stat| {
            stat.lines()
                .find_map(|line| line.strip_prefix("inactive_file "))
                .and_then(|count| count.trim().parse::<u64>().ok())
        })
        .unwrap_or(0);

    Some(current.saturating_sub(inactive))
}

/// A count of CPUs as a person says it: `2 CPUs`, `1.5 CPUs`, `1 CPU`.
pub fn cpus_text(cpus: f64) -> String {
    if (cpus - 1.0).abs() < f64::EPSILON {
        return "1 CPU".to_owned();
    }

    if cpus.fract().abs() < 0.005 {
        format!("{cpus:.0} CPUs")
    } else {
        format!("{} CPUs", format!("{cpus:.2}").trim_end_matches('0'))
    }
}

fn cpus_text_int(cpus: usize) -> String {
    cpus_text(cpus as f64)
}

/// `cpu.max`'s quota and period, or none for `max`, no quota.
fn parse_cpu_max(text: &str) -> Option<(u64, u64)> {
    let mut fields = text.split_whitespace();
    let quota = fields.next()?.parse().ok()?;
    let period = fields
        .next()
        .map_or(Some(100_000), |field| field.parse().ok())?;
    Some((quota, period))
}

/// The CPUs a list such as `0-3,6,8-9` names.
fn count_cpus(text: &str) -> Option<usize> {
    let mut count = 0;

    for range in text.trim().split(',').filter(|range| !range.is_empty()) {
        count += match range.split_once('-') {
            Some((first, last)) => {
                let first: usize = first.parse().ok()?;
                let last: usize = last.parse().ok()?;
                last.checked_sub(first)? + 1
            }
            None => {
                range.parse::<usize>().ok()?;
                1
            }
        };
    }

    (count > 0).then_some(count)
}

/// The kernel's count of processes in the cgroup killed for memory, from
/// `memory.events`.
pub fn oom_kills(dir: &Path) -> Option<u64> {
    std::fs::read_to_string(dir.join("memory.events"))
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("oom_kill "))?
        .trim()
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cgroup(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("temporary directory");
        std::fs::write(dir.path().join("cgroup.controllers"), "cpu memory\n").expect("write");

        for (name, text) in files {
            std::fs::write(dir.path().join(name), text).expect("write");
        }

        dir
    }

    #[test]
    fn the_cpu_counters_are_read_from_cpu_stat_and_a_missing_one_is_zero() {
        // What a kernel writes for a cgroup with a quota.

        let dir = cgroup(&[
            ("cpu.max", "10000 100000\n"),
            (
                "cpu.stat",
                "usage_usec 4123456\nuser_usec 3000000\nsystem_usec 1123456\n\
                 core_sched.force_idle_usec 0\nnr_periods 880\nnr_throttled 412\n\
                 throttled_usec 36500000\nnr_bursts 0\nburst_usec 0\n",
            ),
        ]);
        let limits = Limits::read_from(dir.path(), "0::/\n").expect("limits");
        assert_eq!(
            limits.cpu_stat,
            CpuStat {
                periods: 880,
                throttled_periods: 412,
                throttled_us: 36_500_000,
                usage_us: 4_123_456,
            }
        );

        // Without a quota the kernel writes the usage alone.

        let stat = CpuStat::parse("usage_usec 77\nuser_usec 70\nsystem_usec 7\n");
        assert_eq!(
            stat,
            CpuStat {
                usage_us: 77,
                ..CpuStat::default()
            }
        );

        // No file, or one that is not what it should be: every counter 0.

        let dir = cgroup(&[("cpu.max", "max 100000\n")]);
        let limits = Limits::read_from(dir.path(), "0::/\n").expect("limits");
        assert_eq!(limits.cpu_stat, CpuStat::default());
        assert_eq!(
            CpuStat::parse("nr_periods many\nnr_throttled\n"),
            CpuStat::default()
        );
    }

    #[test]
    fn the_throttled_share_is_of_the_periods_between_two_readings() {
        let before = CpuStat {
            periods: 1_000,
            throttled_periods: 100,
            ..CpuStat::default()
        };
        let after = CpuStat {
            periods: 1_600,
            throttled_periods: 250,
            ..CpuStat::default()
        };
        assert_eq!(after.throttled_share_since(&before), Some(0.25));

        // No period passed: there is no quota, or nothing ran.

        assert_eq!(after.throttled_share_since(&after), None);

        // The counters went back: the cgroup was made again.

        assert_eq!(before.throttled_share_since(&after), None);
    }

    #[test]
    fn the_throttled_share_is_over_the_last_minute_of_readings() {
        let stat = |periods, throttled_periods| CpuStat {
            periods,
            throttled_periods,
            ..CpuStat::default()
        };
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut throttling = Throttling::default();

        // One reading is no share, and neither are two without a period
        // between them, which is a cgroup without a quota.

        assert_eq!(throttling.record(at(0), stat(0, 0)), None);
        assert_eq!(throttling.record(at(1), stat(0, 0)), None);

        // Throttled in half the periods since the first reading.

        assert_eq!(throttling.record(at(10), stat(100, 50)), Some(0.5));

        // Then in none: the share falls as the minute fills, and what
        // is over a minute old no longer counts.

        assert_eq!(throttling.record(at(30), stat(300, 50)), Some(50.0 / 300.0));
        assert_eq!(throttling.record(at(71), stat(710, 50)), Some(0.0));

        // Readings under a second apart are not kept, yet each gets its
        // share.

        assert_eq!(throttling.record(at(71), stat(712, 52)), Some(2.0 / 612.0));
        assert!(throttling.readings.len() <= 4, "{:?}", throttling.readings);

        // The counters went back: the cgroup was made again.

        assert_eq!(throttling.record(at(80), stat(5, 5)), None);
        assert_eq!(throttling.record(at(81), stat(15, 10)), Some(0.5));
    }

    #[test]
    fn the_cpus_allowed_are_the_quota_rounded_up_and_held_to_the_cpus() {
        let dir = cgroup(&[
            ("cpu.max", "150000 100000\n"),
            ("cpuset.cpus.effective", "0-63\n"),
        ]);
        let limits = Limits::read_from(dir.path(), "0::/\n").expect("limits");
        assert_eq!(limits.cpus_allowed(), Some((2, "cpu.max")));
        assert_eq!(
            limits.describe(),
            "1.5 CPUs from cpu.max 150000 100000, no memory.max"
        );

        let dir = cgroup(&[
            ("cpu.max", "800000 100000\n"),
            ("cpuset.cpus.effective", "0-1,4\n"),
        ]);
        let limits = Limits::read_from(dir.path(), "0::/\n").expect("limits");
        assert_eq!(limits.cpus_allowed(), Some((3, "cpuset.cpus.effective")));

        let dir = cgroup(&[
            ("cpu.max", "max 100000\n"),
            ("cpuset.cpus.effective", "2-5\n"),
        ]);
        let limits = Limits::read_from(dir.path(), "0::/\n").expect("limits");
        assert_eq!(limits.cpus_allowed(), None);

        let dir = cgroup(&[("cpu.max", "1000 100000\n")]);
        let limits = Limits::read_from(dir.path(), "0::/\n").expect("limits");
        assert_eq!(limits.cpus_allowed(), Some((1, "cpu.max")));

        let dir = cgroup(&[
            ("cpu.max", "200000 100000\n"),
            ("cpuset.cpus.effective", "0-1\n"),
        ]);
        let limits = Limits::read_from(dir.path(), "0::/\n").expect("limits");
        assert_eq!(limits.cpus_allowed(), Some((2, "cpuset.cpus.effective")));
    }

    #[test]
    fn the_headroom_is_a_tenth_of_the_limit_and_at_least_128_mib() {
        assert_eq!(headroom(4 << 30), (4u64 << 30) / 100 * 10);
        assert_eq!(headroom(1 << 30), 128 << 20);

        let dir = cgroup(&[
            ("cpu.max", "200000 100000\n"),
            ("memory.max", "1073741824\n"),
        ]);
        let limits = Limits::read_from(dir.path(), "0::/\n").expect("limits");
        assert_eq!(limits.headroom(), Some(128 << 20));
        assert_eq!(
            limits.describe(),
            "2 CPUs from cpu.max 200000 100000, memory.max 1.0GB with 128MB of headroom"
        );

        let dir = cgroup(&[("memory.max", "max\n")]);
        let limits = Limits::read_from(dir.path(), "0::/\n").expect("limits");
        assert_eq!(limits.headroom(), None);
        assert_eq!(limits.memory(), None);
    }

    #[test]
    fn what_is_used_leaves_out_inactive_file_pages() {
        let dir = cgroup(&[
            ("memory.max", "1073741824\n"),
            ("memory.current", "943718400\n"),
            (
                "memory.stat",
                "anon 600000000\nfile 300000000\ninactive_file 104857600\n",
            ),
        ]);
        let limits = Limits::read_from(dir.path(), "0::/\n").expect("limits");
        let memory = limits.memory().expect("memory");
        assert_eq!(memory.used, 943_718_400 - 104_857_600);
        assert_eq!(memory.left(), (1 << 30) - (943_718_400 - 104_857_600));
        assert_eq!(memory.headroom(), 128 << 20);
    }

    #[test]
    fn a_change_is_said_limit_by_limit() {
        let dir = cgroup(&[
            ("cpu.max", "200000 100000\n"),
            ("memory.max", "1073741824\n"),
        ]);
        let before = Limits::read_from(dir.path(), "0::/\n").expect("limits");
        assert!(before.again().changes(&before).is_empty());

        std::fs::write(dir.path().join("memory.max"), "2147483648\n").expect("write");
        std::fs::write(dir.path().join("cpu.max"), "max 100000\n").expect("write");
        assert_eq!(
            before.again().changes(&before),
            [
                "cpu.max from 200000 100000 to max",
                "memory.max from 1.0GB to 2.0GB"
            ]
        );
    }

    #[test]
    fn a_path_the_mount_does_not_hold_is_read_at_its_root() {
        let dir = cgroup(&[("memory.max", "1073741824\n")]);
        let limits = Limits::read_from(dir.path(), "0::/kubepods/pod1/abc\n").expect("limits");
        assert_eq!(limits.dir, dir.path());
        assert_eq!(limits.memory_max, Some(1 << 30));

        let empty = tempfile::tempdir().expect("temporary directory");
        assert_eq!(Limits::read_from(empty.path(), "0::/\n"), None);
        assert_eq!(Limits::read_from(dir.path(), "1:cpu:/\n"), None);
    }

    #[test]
    fn oom_kills_are_counted_from_memory_events() {
        let dir = cgroup(&[(
            "memory.events",
            "low 0\nhigh 0\nmax 12\noom 2\noom_kill 2\noom_group_kill 0\n",
        )]);
        assert_eq!(oom_kills(dir.path()), Some(2));
    }
}
