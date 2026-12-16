//! The limit on this process's open files (design specification section
//! 4.18, ADR 0144, issue 1356). A server holds a descriptor or two for
//! every connection, and the soft limit a login shell or a container
//! gives, often 1024, is far below what one serves. The processes that
//! serve raise their soft limit towards the hard one when they start, and
//! what they start inherits it.

use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};

/// The most the soft limit is raised to, which is what the packaged
/// systemd units set. A hard limit may be far higher, or none at all, and
/// a soft limit in the hundreds of millions costs the programs that walk
/// every possible descriptor, or size a table by the limit, minutes or
/// gigabytes; nothing Muru serves needs more than this.
pub const CEILING: u64 = 1_048_576;

/// What macOS documents as the most a soft limit may be when the hard one
/// is unlimited (OPEN_MAX), for the systems that refuse more.
const DOCUMENTED_MOST: u64 = 10_240;

/// A soft limit that was raised.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Raised {
    /// What it was.
    pub from: u64,
    /// What it is now.
    pub to: u64,
}

/// What a soft limit is raised to under a hard limit: the hard limit, or
/// the ceiling when that is lower. `None` when the soft limit is already
/// there or beyond, an unlimited one included.
pub fn target(soft: Option<u64>, hard: Option<u64>) -> Option<u64> {
    let to = hard.map_or(CEILING, |hard| hard.min(CEILING));
    (soft? < to).then_some(to)
}

/// Raise this process's soft limit on open files to its hard limit, and
/// no higher than [`CEILING`]. Returns the change when one was made. A
/// limit that cannot be raised is left as it is: the process serves with
/// what it was given.
pub fn raise() -> Option<Raised> {
    let limit = getrlimit(Resource::Nofile);
    let from = limit.current?;
    let to = target(limit.current, limit.maximum)?;

    let set = |to: u64| {
        setrlimit(
            Resource::Nofile,
            Rlimit {
                current: Some(to),
                maximum: limit.maximum,
            },
        )
        .is_ok()
    };

    if set(to) {
        return Some(Raised { from, to });
    }

    // macOS has refused a soft limit above the kernel's own bound on a
    // process's files, which the hard limit does not show.

    let lower = cfg!(target_os = "macos") && from < DOCUMENTED_MOST && DOCUMENTED_MOST < to;

    (lower && set(DOCUMENTED_MOST)).then_some(Raised {
        from,
        to: DOCUMENTED_MOST,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_soft_limit_goes_to_the_hard_limit_and_no_higher_than_the_ceiling() {
        assert_eq!(target(Some(1024), Some(4096)), Some(4096));
        assert_eq!(target(Some(1024), Some(CEILING)), Some(CEILING));
        assert_eq!(target(Some(1024), Some(1 << 30)), Some(CEILING));
        assert_eq!(target(Some(1024), None), Some(CEILING));
    }

    #[test]
    fn a_soft_limit_already_there_is_left() {
        assert_eq!(target(Some(4096), Some(4096)), None);
        assert_eq!(target(Some(CEILING), None), None);
        assert_eq!(target(Some(1 << 30), Some(1 << 30)), None);
        assert_eq!(target(None, None), None);
    }
}
