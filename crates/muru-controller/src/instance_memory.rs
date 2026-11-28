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
use std::time::Duration;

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
