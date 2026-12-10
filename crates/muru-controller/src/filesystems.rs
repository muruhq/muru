//! The file systems the directories Muru writes to are on (design
//! specification section 11.11, issue 1258): each one's size and room,
//! for the status and the metrics, and the warning before one fills.
//!
//! A volume can be mounted on a directory beneath the state directory,
//! so the root of each location is not enough: every directory written
//! to is asked for its file system, and the directories are grouped by
//! device, so that a file system is reported once, with what of Muru's
//! is on it.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use muru_proto::admin::v1 as pb;

/// `[daemon] disk_warning` where the file sets none.
pub const DEFAULT_WARNING: &str = "10%";

/// How often the daemon checks its file systems against the threshold.
pub const CHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

/// A directory of Muru's, with what the status calls it: `state`,
/// `envs`, `data:APP` and so on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dir {
    /// What it is for.
    pub name: String,
    /// Where it is.
    pub path: PathBuf,
}

impl Dir {
    /// The directory at `path`, called `name`.
    pub fn new(name: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        Self {
            name: name.into(),
            path: path.into(),
        }
    }
}

/// What a file system says of itself, through one directory on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reading {
    /// The device, `st_dev` of the directory.
    pub device: u64,
    /// Its size in bytes.
    pub size: u64,
    /// The bytes an unprivileged process may still write.
    pub avail: u64,
    /// How many inodes it has; 0 where it reports none.
    pub inodes: u64,
    /// The inodes an unprivileged process may still take.
    pub inodes_avail: u64,
}

/// Ask the file system that holds `path`; none for a path that does
/// not exist or a system that does not say.
pub fn read(path: &Path) -> Option<Reading> {
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::MetadataExt as _;

    let device = std::fs::metadata(path).ok()?.dev();
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;

    // SAFETY: statvfs is plain data that all-zero bytes are a valid value
    // of, the path is a NUL-terminated string this frame owns, and statvfs
    // fills the structure this frame owns.

    let found = unsafe {
        let mut found: libc::statvfs = std::mem::zeroed();

        if libc::statvfs(path.as_ptr(), &mut found) != 0 {
            return None;
        }

        found
    };

    // The types of the fields differ between systems.

    #[allow(clippy::unnecessary_cast)]
    let block = found.f_frsize as u64;

    #[allow(clippy::unnecessary_cast)]
    Some(Reading {
        device,
        size: (found.f_blocks as u64).saturating_mul(block),
        avail: (found.f_bavail as u64).saturating_mul(block),
        inodes: found.f_files as u64,
        inodes_avail: found.f_favail as u64,
    })
}

/// A device as the status writes it, its major and minor numbers.
fn device_text(device: u64) -> String {
    // The argument's type differs between systems.

    #[allow(clippy::unnecessary_cast, clippy::useless_conversion)]
    let device = device as libc::dev_t;

    format!("{}:{}", libc::major(device), libc::minor(device))
}

/// The threshold under which a file system is low, `[daemon]
/// disk_warning`: a share of its size, which holds for its inodes too,
/// or a size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Threshold {
    /// A share of the file system, from 0 to 1.
    Share(f64),
    /// So many bytes.
    Bytes(u64),
}

impl Default for Threshold {
    fn default() -> Self {
        Self::Share(0.1)
    }
}

impl Threshold {
    /// The threshold `text` writes: a share as `10%`, or a size as
    /// `1GB`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();

        let Some(share) = text.strip_suffix('%') else {
            return muru_config::parse_size(text).map(Self::Bytes);
        };

        match share.trim().parse::<f64>() {
            Ok(share) if (0.0..=100.0).contains(&share) => Ok(Self::Share(share / 100.0)),
            _ => Err(format!("{text:?} is not a share from 0% to 100%")),
        }
    }

    /// As the configuration writes it.
    pub fn text(&self) -> String {
        match self {
            Self::Share(share) => format!("{}%", share * 100.0),
            Self::Bytes(bytes) => muru_config::format_size(*bytes),
        }
    }

    /// The bytes and the inodes a file system must have left, each
    /// raised by `margin` of itself.
    fn floors(&self, system: &pb::FileSystem, margin: f64) -> (f64, f64) {
        let (bytes, inodes) = match self {
            Self::Share(share) => (
                system.size_bytes as f64 * share,
                system.inodes as f64 * share,
            ),
            Self::Bytes(bytes) => (*bytes as f64, 0.0),
        };

        (bytes * (1.0 + margin), inodes * (1.0 + margin))
    }

    /// Whether the file system has less room, or fewer inodes, than the
    /// threshold.
    pub fn low(&self, system: &pb::FileSystem) -> bool {
        let (bytes, inodes) = self.floors(system, 0.0);

        (system.avail_bytes as f64) < bytes || (system.inodes_avail as f64) < inodes
    }

    /// Whether the file system is back above the threshold by a tenth of
    /// it, which is what ends a warning, so that one hovering at the
    /// line does not raise a stream of them.
    pub fn recovered(&self, system: &pb::FileSystem) -> bool {
        let (bytes, inodes) = self.floors(system, 0.1);

        system.avail_bytes as f64 >= bytes && system.inodes_avail as f64 >= inodes
    }
}

/// The file systems `dirs` are on, as `read` answers for each: one
/// entry a device, in the order its first directory comes, with every
/// directory on it. A directory that cannot be read, one that does not
/// exist yet among them, is on none.
pub fn group(
    dirs: &[Dir],
    read: impl Fn(&Path) -> Option<Reading>,
    threshold: &Threshold,
) -> Vec<pb::FileSystem> {
    let mut systems: Vec<(u64, pb::FileSystem)> = Vec::new();

    for dir in dirs {
        let Some(reading) = read(&dir.path) else {
            continue;
        };

        if let Some((_, system)) = systems
            .iter_mut()
            .find(|(device, _)| *device == reading.device)
        {
            system.dirs.push(dir.name.clone());
            continue;
        }

        systems.push((
            reading.device,
            pb::FileSystem {
                device: device_text(reading.device),
                path: dir.path.display().to_string(),
                dirs: vec![dir.name.clone()],
                size_bytes: reading.size,
                avail_bytes: reading.avail,
                inodes: reading.inodes,
                inodes_avail: reading.inodes_avail,
                low: false,
            },
        ));
    }

    systems
        .into_iter()
        .map(|(_, system)| pb::FileSystem {
            low: threshold.low(&system),
            ..system
        })
        .collect()
}

/// The file systems `dirs` are on now.
pub fn systems(dirs: &[Dir], threshold: &Threshold) -> Vec<pb::FileSystem> {
    group(dirs, read, threshold)
}

/// The directories a daemon writes to: its four locations, what it
/// keeps beneath the state directory, and each application's data
/// directory, with its media and uploads parts where they are
/// elsewhere than in it.
pub fn daemon_dirs(
    locations: &crate::locations::Locations,
    python: Option<&Path>,
    apps: &[crate::model::App],
) -> Vec<Dir> {
    let state = &locations.state.path;

    let mut dirs = vec![
        Dir::new("state", state),
        Dir::new("run", &locations.run.path),
        Dir::new("log", &locations.logs.path),
        Dir::new("cache", &locations.cache.path),
        Dir::new("envs", state.join("envs")),
        Dir::new("uv-cache", state.join("uv-cache")),
        Dir::new(
            "python",
            python.map_or_else(|| state.join("python"), Path::to_path_buf),
        ),
        Dir::new("sources", state.join(crate::sources::DIRECTORY)),
        Dir::new("static", state.join("static")),
        Dir::new("spool", state.join("spool")),
    ];

    for app in apps {
        dirs.extend(data_dirs(
            &crate::places::app_data(state, app),
            Some(&app.name),
        ));
    }

    dirs
}

/// An application's data directory, and its media and uploads parts
/// where they are not beneath it; named for `app` under a daemon, which
/// has several.
pub fn data_dirs(data: &muru_config::places::DataDirs, app: Option<&str>) -> Vec<Dir> {
    let name = |part: &str| match app {
        Some(app) => format!("{part}:{app}"),
        None => part.to_owned(),
    };

    let mut dirs = vec![Dir::new(name("data"), &data.data)];

    for (part, path) in [("media", &data.media), ("uploads", &data.uploads)] {
        if !path.starts_with(&data.data) {
            dirs.push(Dir::new(name(part), path));
        }
    }

    dirs
}

/// A file system as a line says it: where it is, what of Muru's is on
/// it and its room.
pub fn describe(system: &pb::FileSystem) -> String {
    format!("{} {}", named(system), room(system))
}

/// Where a file system is and what of Muru's is on it.
fn named(system: &pb::FileSystem) -> String {
    format!("{} ({})", system.path, system.dirs.join(", "))
}

/// A file system's room, of its size.
fn room(system: &pb::FileSystem) -> String {
    format!(
        "{} free of {}",
        crate::disk::human_size(system.avail_bytes),
        crate::disk::human_size(system.size_bytes),
    )
}

/// What a warning says of a file system under `threshold`: where it
/// is, what is on it, its room and inodes, and the threshold.
pub fn low_message(system: &pb::FileSystem, threshold: &Threshold) -> String {
    format!(
        "the file system at {} has {}{}, under the {} of [daemon] disk_warning",
        named(system),
        room(system),
        inodes_note(system),
        threshold.text()
    )
}

/// What a check of the file systems found to say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// `disk.low` or `disk.recovered`.
    pub kind: &'static str,
    /// The event's subject: what the first of Muru's directories on the
    /// file system is called, `state` or `data:APP`, which is short and
    /// says which file system it is in Muru's terms.
    pub subject: String,
    /// The event's message.
    pub message: String,
}

/// Which file systems were low when last checked, kept in memory, so a
/// daemon that starts on a low file system says so once.
#[derive(Debug, Default)]
pub struct Watch {
    low: BTreeSet<String>,
}

impl Watch {
    /// Check the file systems against the threshold: one `disk.low` for
    /// each that has gone under it since the last check, and one
    /// `disk.recovered` for each that was low and is above it again by
    /// the margin. A file system that is no longer listed is forgotten.
    pub fn check(&mut self, systems: &[pb::FileSystem], threshold: &Threshold) -> Vec<Change> {
        let mut changes = Vec::new();

        self.low
            .retain(|device| systems.iter().any(|system| system.device == *device));

        for system in systems {
            let was_low = self.low.contains(&system.device);

            if !was_low && threshold.low(system) {
                self.low.insert(system.device.clone());
                changes.push(Change {
                    kind: "disk.low",
                    subject: system.dirs.first().cloned().unwrap_or_default(),
                    message: low_message(system, threshold),
                });
            } else if was_low && threshold.recovered(system) {
                self.low.remove(&system.device);
                changes.push(Change {
                    kind: "disk.recovered",
                    subject: system.dirs.first().cloned().unwrap_or_default(),
                    message: format!(
                        "the file system at {} has {}{}, above the {} of [daemon] disk_warning \
                         again",
                        named(system),
                        room(system),
                        inodes_note(system),
                        threshold.text()
                    ),
                });
            }
        }

        changes
    }
}

/// The inodes left, for a file system that counts them.
fn inodes_note(system: &pb::FileSystem) -> String {
    if system.inodes == 0 {
        return String::new();
    }

    format!(
        " and {} inodes free of {}",
        system.inodes_avail, system.inodes
    )
}

/// The file systems as metrics (section 11.1): one series a file
/// system, labelled with its device and what of Muru's is on it, so a
/// sum over the series counts none twice. The inode series are absent
/// for a file system that counts none.
pub fn samples(systems: &[pb::FileSystem]) -> Vec<muru_edge::metrics::Sample> {
    let mut samples = Vec::new();

    for system in systems {
        let dirs = system.dirs.join(",");
        let labels = [("device", system.device.as_str()), ("dirs", dirs.as_str())];

        samples.push(muru_edge::metrics::Sample::new(
            "muru_filesystem_size_bytes",
            &labels,
            system.size_bytes as f64,
        ));
        samples.push(muru_edge::metrics::Sample::new(
            "muru_filesystem_avail_bytes",
            &labels,
            system.avail_bytes as f64,
        ));

        if system.inodes == 0 {
            continue;
        }

        samples.push(muru_edge::metrics::Sample::new(
            "muru_filesystem_inodes",
            &labels,
            system.inodes as f64,
        ));
        samples.push(muru_edge::metrics::Sample::new(
            "muru_filesystem_inodes_avail",
            &labels,
            system.inodes_avail as f64,
        ));
    }

    samples
}

/// A cgroup's figures as metrics (section 11.1), each absent where it
/// does not apply: the memory limit and the headroom without a
/// `memory.max`, and the quota without a `cpu.max`.
pub fn cgroup_samples(limits: &pb::CgroupLimits) -> Vec<muru_edge::metrics::Sample> {
    let sample = |name: &str, value: f64| muru_edge::metrics::Sample::new(name, &[], value);
    let mut samples = vec![sample(
        "muru_cgroup_memory_used_bytes",
        limits.memory_used as f64,
    )];

    if limits.memory_max > 0 {
        samples.push(sample(
            "muru_cgroup_memory_max_bytes",
            limits.memory_max as f64,
        ));
        samples.push(sample(
            "muru_cgroup_memory_headroom_bytes",
            limits.headroom as f64,
        ));
    }

    if limits.cpu_quota > 0.0 {
        samples.push(sample("muru_cgroup_cpu_quota", limits.cpu_quota));
    }

    // Issue 1295: cpu.stat's counters. The usage is there with or
    // without a quota; the periods and the throttling count only under
    // one, so without one they are left out rather than given as 0.

    if limits.cpu_usage_us > 0 {
        samples.push(sample(
            "muru_cgroup_cpu_usage_seconds_total",
            limits.cpu_usage_us as f64 / 1e6,
        ));
    }

    if limits.cpu_quota > 0.0 {
        samples.push(sample(
            "muru_cgroup_cpu_periods_total",
            limits.cpu_periods as f64,
        ));
        samples.push(sample(
            "muru_cgroup_cpu_throttled_periods_total",
            limits.cpu_throttled_periods as f64,
        ));
        samples.push(sample(
            "muru_cgroup_cpu_throttled_seconds_total",
            limits.cpu_throttled_us as f64 / 1e6,
        ));
    }

    samples
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;

    fn reading(device: u64, size: u64, avail: u64) -> Reading {
        Reading {
            device,
            size,
            avail,
            inodes: 1000,
            inodes_avail: 900,
        }
    }

    #[test]
    fn directories_on_one_device_are_one_file_system_and_a_mount_beneath_is_apart() {
        let dirs = [
            Dir::new("state", "/var/lib/muru"),
            Dir::new("log", "/var/log/muru"),
            Dir::new("envs", "/var/lib/muru/envs"),
            Dir::new("python", "/var/lib/muru/python"),
            Dir::new("data:site", "/var/lib/muru/data/site"),
        ];

        // The data directory is a volume mounted beneath the state
        // directory, the interpreters' directory does not exist yet,
        // and the rest are on one device.

        let read = |path: &Path| match path.to_str()? {
            "/var/lib/muru/data/site" => Some(reading(0x803, 20 * GB, GB)),
            "/var/lib/muru/python" => None,
            _ => Some(reading(0x801, 10 * GB, 4 * GB)),
        };
        let systems = group(&dirs, read, &Threshold::default());

        assert_eq!(systems.len(), 2);
        assert_eq!(systems[0].path, "/var/lib/muru");
        assert_eq!(systems[0].dirs, ["state", "log", "envs"]);
        assert_eq!(
            (systems[0].size_bytes, systems[0].avail_bytes),
            (10 * GB, 4 * GB)
        );
        assert!(!systems[0].low);
        assert_eq!(systems[1].path, "/var/lib/muru/data/site");
        assert_eq!(systems[1].dirs, ["data:site"]);
        assert!(systems[1].low);
        assert_ne!(systems[0].device, systems[1].device);

        // One series a file system, so a sum counts none twice.

        let sizes: Vec<_> = samples(&systems)
            .into_iter()
            .filter(|sample| sample.name == "muru_filesystem_size_bytes")
            .collect();
        assert_eq!(sizes.len(), 2);
        assert!(
            sizes[0]
                .labels
                .contains(&("dirs".to_owned(), "state,log,envs".to_owned()))
        );
    }

    #[test]
    fn an_applications_parts_are_listed_where_they_are_outside_its_data_directory() {
        let inside = muru_config::places::DataDirs::new("/srv/data".into(), None, None);
        assert_eq!(
            data_dirs(&inside, Some("shop")),
            [Dir::new("data:shop", "/srv/data")]
        );

        let apart =
            muru_config::places::DataDirs::new("/srv/data".into(), Some("/mnt/media"), None);
        assert_eq!(
            data_dirs(&apart, None),
            [
                Dir::new("data", "/srv/data"),
                Dir::new("media", "/mnt/media")
            ]
        );
    }

    #[test]
    fn a_threshold_is_a_share_or_a_size_and_a_warning_ends_a_margin_above_it() {
        assert_eq!(Threshold::parse("10%"), Ok(Threshold::Share(0.1)));
        assert_eq!(Threshold::parse("1GB"), Ok(Threshold::Bytes(GB)));
        assert_eq!(
            Threshold::parse(" 2.5 % ").map(|t| t.text()),
            Ok("2.5%".to_owned())
        );
        assert!(Threshold::parse("110%").is_err());
        assert!(Threshold::parse("some").is_err());

        let system = |avail: u64, inodes_avail: u64| pb::FileSystem {
            device: "8:1".to_owned(),
            path: "/var/lib/muru".to_owned(),
            dirs: vec!["state".to_owned(), "envs".to_owned()],
            size_bytes: 10 * GB,
            avail_bytes: avail,
            inodes: 1000,
            inodes_avail,
            low: false,
        };
        let share = Threshold::default();
        let mut watch = Watch::default();

        // Above the line nothing is said; under it, once.

        assert!(watch.check(&[system(2 * GB, 900)], &share).is_empty());
        let low = watch.check(&[system(GB / 2, 900)], &share);
        assert_eq!(low.len(), 1);
        assert_eq!(
            (low[0].kind, low[0].subject.as_str()),
            ("disk.low", "state")
        );
        assert_eq!(
            low[0].message,
            "the file system at /var/lib/muru (state, envs) has 512.0MB free of 10.0GB and 900 \
             inodes free of 1000, under the 10% of [daemon] disk_warning"
        );
        assert!(watch.check(&[system(GB / 4, 900)], &share).is_empty());

        // Back over the line but within the margin it stays low, and a
        // tenth above the threshold it has recovered.

        assert!(watch.check(&[system(GB + GB / 20, 900)], &share).is_empty());
        let recovered = watch.check(&[system(GB + GB / 5, 900)], &share);
        assert_eq!(recovered[0].kind, "disk.recovered");

        // A share holds for the inodes too; a size is of bytes alone.

        assert_eq!(
            watch.check(&[system(5 * GB, 50)], &share)[0].kind,
            "disk.low"
        );
        let size = Threshold::Bytes(GB);
        assert!(!size.low(&system(5 * GB, 0)));
        assert!(size.low(&system(GB / 2, 900)));
    }

    #[test]
    fn a_directory_says_its_file_system_and_a_missing_one_says_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let found = read(directory.path()).unwrap();

        assert!(found.size >= found.avail && found.avail > 0, "{found:?}");
        assert_eq!(read(&directory.path().join("no/such/place")), None);

        // Two directories of one file system are one entry.

        std::fs::create_dir(directory.path().join("envs")).unwrap();
        let dirs = [
            Dir::new("state", directory.path()),
            Dir::new("envs", directory.path().join("envs")),
            Dir::new("python", directory.path().join("python")),
        ];
        let systems = systems(&dirs, &Threshold::Bytes(0));

        assert_eq!(systems.len(), 1, "{systems:?}");
        assert_eq!(systems[0].dirs, ["state", "envs"]);
        assert!(!systems[0].low);
    }

    #[test]
    fn a_cgroups_cpu_counters_are_samples_and_the_throttling_only_under_a_quota() {
        let named = |limits: &pb::CgroupLimits| -> Vec<(String, f64)> {
            cgroup_samples(limits)
                .into_iter()
                .filter(|sample| sample.name.starts_with("muru_cgroup_cpu_"))
                .map(|sample| (sample.name.clone(), sample.value))
                .collect()
        };

        // Under a quota: what cpu.stat counted, the times in seconds.

        let limits = pb::CgroupLimits {
            cpu_quota: 0.5,
            cpu_periods: 880,
            cpu_throttled_periods: 412,
            cpu_throttled_us: 36_500_000,
            cpu_usage_us: 4_250_000,
            ..pb::CgroupLimits::default()
        };
        assert_eq!(
            named(&limits),
            [
                ("muru_cgroup_cpu_quota".to_owned(), 0.5),
                ("muru_cgroup_cpu_usage_seconds_total".to_owned(), 4.25),
                ("muru_cgroup_cpu_periods_total".to_owned(), 880.0),
                ("muru_cgroup_cpu_throttled_periods_total".to_owned(), 412.0),
                ("muru_cgroup_cpu_throttled_seconds_total".to_owned(), 36.5),
            ]
        );

        // Without one the kernel counts the usage alone, and a cgroup
        // whose cpu.stat was not read has none of them.

        let limits = pb::CgroupLimits {
            cpu_usage_us: 1_500_000,
            ..pb::CgroupLimits::default()
        };
        assert_eq!(
            named(&limits),
            [("muru_cgroup_cpu_usage_seconds_total".to_owned(), 1.5)]
        );
        assert_eq!(named(&pb::CgroupLimits::default()), []);
    }
}
