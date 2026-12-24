//! Built-in log rotation (design specification section 11.3): the daemon
//! renames a log that has reached its size or its period, has every
//! writer reopen its file by name, compresses the renamed file in the
//! background and removes the archives past the count or the age it
//! keeps.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use muru_proto::admin::v1 as pb;
use tokio::sync::mpsc;

/// Held while an archive is compressed and while archives are counted
/// and removed, so a prune never counts an archive twice, once as the
/// file being compressed and once as its compressed form.
static ARCHIVES: Mutex<()> = Mutex::new(());

/// When a log is rotated by the clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Every {
    /// Never by the clock; by size alone.
    Off,
    /// At the top of every hour, UTC.
    Hourly,
    /// At midnight, UTC.
    Daily,
    /// At midnight on Mondays, UTC.
    Weekly,
}

/// How archives are compressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compress {
    /// Not at all.
    Off,
    /// With zstd, as `.zst`.
    Zstd,
    /// With gzip, as `.gz`.
    Gzip,
}

/// The rotation policy of the daemon's `[logs]` table, with the defaults
/// of appendix C: daily, fourteen archives, zstd.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    /// Rotate when a file reaches this many bytes, when set.
    pub size: Option<u64>,
    /// Rotate by the clock.
    pub every: Every,
    /// The most archives kept per log, the newest; none for no limit by
    /// count, which is what `max_age` alone gives (issue 1260).
    pub keep: Option<usize>,
    /// Archives last written longer ago than this are removed, when
    /// set.
    pub max_age: Option<Duration>,
    /// How archives are compressed.
    pub compress: Compress,
}

impl Policy {
    /// The archives kept per log where the table gives neither `keep`
    /// nor `max_age`.
    pub const KEEP: usize = 14;
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            size: None,
            every: Every::Daily,
            keep: Some(Self::KEEP),
            max_age: None,
            compress: Compress::Zstd,
        }
    }
}

impl Policy {
    /// The policy a `[logs]` table describes, or none when rotation is
    /// external. With `rotate = "external"` the keys that say how the
    /// daemon rotates and what it keeps are refused (issue 1260), since
    /// whatever rotates the files decides both and a key left in the
    /// table would say something that does not hold.
    pub fn from_table(table: Option<&muru_config::Logs>) -> anyhow::Result<Option<Self>> {
        let Some(table) = table else {
            return Ok(Some(Self::default()));
        };

        match table.rotate.as_deref() {
            None | Some("built-in") => {}
            Some("external") => {
                let stated: Vec<&str> = [
                    ("size", table.size.is_some()),
                    ("every", table.every.is_some()),
                    ("keep", table.keep.is_some()),
                    ("max_age", table.max_age.is_some()),
                    ("compress", table.compress.is_some()),
                ]
                .into_iter()
                .filter_map(|(key, stated)| stated.then_some(key))
                .collect();

                anyhow::ensure!(
                    stated.is_empty(),
                    "[logs] rotate = \"external\" leaves rotating the logs, and what is kept of \
                     them, to whatever rotates them, so {} cannot be set with it: remove {}",
                    stated.join(", "),
                    if stated.len() == 1 { "it" } else { "them" }
                );

                return Ok(None);
            }
            Some(other) => {
                anyhow::bail!("[logs] rotate must be built-in or external, not {other:?}")
            }
        }

        let max_age = match &table.max_age {
            Some(text) => {
                let age = muru_config::parse_duration(text)
                    .map_err(|error| anyhow::anyhow!("[logs] max_age: {error}"))?;
                anyhow::ensure!(
                    !age.is_zero(),
                    "[logs] max_age must be more than nothing, for example 7d"
                );
                Some(age)
            }
            None => None,
        };

        let defaults = Self::default();

        // With an age and no count, archives are kept by age alone.

        let keep = match (table.keep, max_age) {
            (Some(keep), _) => Some(keep),
            (None, Some(_)) => None,
            (None, None) => defaults.keep,
        };

        Ok(Some(Self {
            size: match &table.size {
                Some(text) => Some(
                    muru_config::parse_size(text)
                        .map_err(|error| anyhow::anyhow!("[logs] size: {error}"))?,
                ),
                None => None,
            },
            every: match table.every.as_deref() {
                None => defaults.every,
                Some("off") => Every::Off,
                Some("hourly") => Every::Hourly,
                Some("daily") => Every::Daily,
                Some("weekly") => Every::Weekly,
                Some(other) => anyhow::bail!(
                    "[logs] every must be off, hourly, daily or weekly, not {other:?}"
                ),
            },
            keep,
            max_age,
            compress: match table.compress.as_deref() {
                None => defaults.compress,
                Some("off") => Compress::Off,
                Some("zstd") => Compress::Zstd,
                Some("gzip") => Compress::Gzip,
                Some(other) => {
                    anyhow::bail!("[logs] compress must be off, zstd or gzip, not {other:?}")
                }
            },
        }))
    }
}

/// Decides when each log is due and rotates it.
pub struct Rotator {
    policy: Policy,
    /// The period each file was last seen in, so a change of period
    /// rotates it once. Restored from the state store at start, so the
    /// comparison carries across a restart of the daemon.
    periods: HashMap<PathBuf, String>,
    /// The records changed since they were last taken for the state store.
    changed: Vec<(String, String)>,
    /// Where the archives removed after a rotation are reported, for
    /// the daemon's `logs.pruned` event.
    pruned: Option<mpsc::UnboundedSender<Vec<pb::PrunedFile>>>,
}

impl Rotator {
    /// A rotator for the policy with no record of any file: nothing is
    /// due for the clock until a file's period changes.
    pub fn new(policy: Policy) -> Self {
        Self::restored(policy, Vec::new())
    }

    /// A rotator that carries on from the records the state store holds,
    /// so a file last seen in an earlier period is due at its next check.
    pub fn restored(policy: Policy, periods: Vec<(String, String)>) -> Self {
        Self {
            policy,
            periods: periods
                .into_iter()
                .map(|(path, period)| (PathBuf::from(path), period))
                .collect(),
            changed: Vec::new(),
            pruned: None,
        }
    }

    /// Report the archives removed after each rotation to `pruned`.
    pub fn report_pruned(mut self, pruned: mpsc::UnboundedSender<Vec<pb::PrunedFile>>) -> Self {
        self.pruned = Some(pruned);
        self
    }

    /// The policy in force.
    pub fn policy(&self) -> &Policy {
        &self.policy
    }

    /// Take a new policy, for the next check of each file: a changed
    /// period rotates each file once, as a period's end does.
    pub fn set_policy(&mut self, policy: Policy) {
        self.policy = policy;
    }

    /// Whether a file is due: it has reached the size, or the period has
    /// changed since it was last seen. A file seen for the first time
    /// only notes its period, and an empty file is never due, its period
    /// still being noted.
    pub fn due(&mut self, path: &Path, now: SystemTime) -> bool {
        let period = period(self.policy.every, now);
        let previous = self.periods.insert(path.to_path_buf(), period.clone());

        if previous.as_ref() != Some(&period) {
            self.changed
                .push((path.display().to_string(), period.clone()));
        }

        let by_clock = previous.is_some_and(|previous| previous != period);
        let length = std::fs::metadata(path).map_or(0, |metadata| metadata.len());
        let by_size = self.policy.size.is_some_and(|limit| length >= limit);

        length > 0 && (by_clock || by_size)
    }

    /// The records changed since this was last called, for the state
    /// store. Taken before anything is rotated, so a file is not rotated
    /// again by a daemon started after a crash.
    pub fn take_changed(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.changed)
    }

    /// Rotate a file: rename it with a timestamp, compress the archive in
    /// the background, and remove the archives the policy no longer
    /// keeps. Returns the archive's path, before compression.
    pub fn rotate(&self, path: &Path, now: SystemTime) -> std::io::Result<PathBuf> {
        let archive = archive_path(path, now);
        std::fs::rename(path, &archive)?;
        recreate(path, &archive)?;
        self.finish(path, archive)
    }

    /// Rotate a file whose writers cannot reopen it (section 9.9: the
    /// instances of a managed HTTP server), or any file with no daemon
    /// running: the contents are copied to the archive and the file
    /// truncated in place, which a writer with
    /// the file open in append mode carries on into. Lines written
    /// between the copy and the truncation are lost.
    pub fn rotate_in_place(&self, path: &Path, now: SystemTime) -> std::io::Result<PathBuf> {
        let archive = archive_path(path, now);
        std::fs::copy(path, &archive)?;
        std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(path)?;
        self.finish(path, archive)
    }

    /// Rotate a file in place and finish the archive before returning,
    /// for a command with nothing to carry on in the background once it
    /// exits. Returns the finished archive's path.
    pub fn rotate_in_place_now(&self, path: &Path, now: SystemTime) -> std::io::Result<PathBuf> {
        let archive = archive_path(path, now);
        std::fs::copy(path, &archive)?;
        std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(path)?;

        let _archives = ARCHIVES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let finished = compress(&archive, self.policy.compress)?;
        prune(path, &self.policy, now);
        Ok(finished)
    }

    /// Compress an archive in the background and prune the old ones.
    fn finish(&self, path: &Path, archive: PathBuf) -> std::io::Result<PathBuf> {
        let policy = self.policy.clone();
        let base = path.to_path_buf();
        let renamed = archive.clone();
        let pruned = self.pruned.clone();
        tokio::task::spawn_blocking(move || {
            let _archives = ARCHIVES
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());

            if let Err(error) = compress(&renamed, policy.compress).map(drop) {
                tracing::warn!(%error, path = %renamed.display(), "compressing a rotated log failed");
            }

            let removed = prune(&base, &policy, SystemTime::now());

            if let (false, Some(pruned)) = (removed.is_empty(), pruned) {
                let _ = pruned.send(removed);
            }
        });
        Ok(archive)
    }
}

/// Where a file rotated now is archived: the file's path with a stamp,
/// the next second's if this one already has an archive in any form, so
/// that a second rotation within a second cannot replace the first.
fn archive_path(path: &Path, now: SystemTime) -> PathBuf {
    let mut moment = now;

    loop {
        let mut archive = path.as_os_str().to_owned();
        archive.push(format!(".{}", stamp(moment)));
        let archive = PathBuf::from(archive);

        let taken = ["", ".zst", ".gz"].iter().any(|suffix| {
            let mut name = archive.as_os_str().to_owned();
            name.push(suffix);
            Path::new(&name).exists()
        });

        if !taken {
            return archive;
        }

        moment += Duration::from_secs(1);
    }
}

/// Create the log afresh with the archive's mode and owner, so a writer
/// that runs as another user (ADR 0026) reopens a file it may write,
/// in a directory it may not create one in.
fn recreate(path: &Path, archive: &Path) -> std::io::Result<()> {
    let metadata = std::fs::metadata(archive)?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    match_mode_and_owner(&file, path, &metadata)
}

/// Give a file the mode and owner of another, so a writer that runs as
/// another user keeps access to it; a chown this user may not make is
/// left, since a daemon that is not root has one user only.
pub(crate) fn match_mode_and_owner(
    file: &std::fs::File,
    path: &Path,
    metadata: &std::fs::Metadata,
) -> std::io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    file.set_permissions(std::fs::Permissions::from_mode(metadata.mode() & 0o7777))?;

    if let Err(error) = std::os::unix::fs::chown(path, Some(metadata.uid()), Some(metadata.gid())) {
        tracing::debug!(%error, path = %path.display(), "the new log keeps this user");
    }

    Ok(())
}

/// The period a time falls in, as a key: the hour, the day or the week.
fn period(every: Every, now: SystemTime) -> String {
    let seconds = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs();
    let days = seconds / 86_400;

    match every {
        Every::Off => String::new(),
        Every::Hourly => format!("h{}", seconds / 3600),
        Every::Daily => format!("d{days}"),
        // 1970-01-01 was a Thursday: shift so weeks start on Monday.
        Every::Weekly => format!("w{}", (days + 3) / 7),
    }
}

/// A timestamp for an archive's name: YYYYMMDD-HHMMSS, UTC.
fn stamp(now: SystemTime) -> String {
    let seconds = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs();
    let (year, month, day) = civil(seconds / 86_400);
    let rest = seconds % 86_400;
    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}",
        rest / 3600,
        (rest % 3600) / 60,
        rest % 60
    )
}

/// The civil date of a day count since 1970-01-01 (Howard Hinnant's
/// algorithm).
fn civil(days: u64) -> (u64, u64, u64) {
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    (year as u64, month as u64, day as u64)
}

/// How long an unfinished archive must have gone unwritten to be taken
/// for what an interrupted compression left. This process compresses one
/// at a time and holds `ARCHIVES` as it does, but a `muructl logs rotate`
/// started without the daemon may still be writing one.
const INTERRUPTED_AFTER: Duration = Duration::from_secs(600);

/// Compress an archive, replacing it with the compressed file. Returns
/// the path it ends up at.
///
/// The compressed file is written under a name of its own and renamed
/// once it is whole and on disk, so a file with an archive's name is
/// always complete (issue 1436). The archive itself is removed only
/// after that, and is left as it was when anything fails.
fn compress(archive: &Path, how: Compress) -> std::io::Result<PathBuf> {
    let suffix = match how {
        Compress::Off => return Ok(archive.to_path_buf()),
        Compress::Zstd => "zst",
        Compress::Gzip => "gz",
    };

    let mut target = archive.as_os_str().to_owned();
    target.push(format!(".{suffix}"));
    let mut partial = target.clone();
    partial.push(crate::log_files::PARTIAL_SUFFIX);
    let (target, partial) = (PathBuf::from(target), PathBuf::from(partial));

    let finished =
        write_compressed(archive, &partial, how).and_then(|()| std::fs::rename(&partial, &target));

    if let Err(error) = finished {
        let _ = std::fs::remove_file(&partial);
        return Err(error);
    }

    std::fs::remove_file(archive)?;
    Ok(target)
}

/// Write an archive's compressed form to `partial`, with the archive's
/// mode and owner from before its first byte (issue 1444).
fn write_compressed(archive: &Path, partial: &Path, how: Compress) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;

    let mut input = std::fs::File::open(archive)?;

    // Private until it has the archive's mode, so nobody the mode shuts
    // out can open it in between.

    let output = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(partial)?;
    match_mode_and_owner(&output, partial, &input.metadata()?)?;

    let output = match how {
        Compress::Zstd => {
            let mut encoder = zstd::stream::write::Encoder::new(output, 3)?;
            std::io::copy(&mut input, &mut encoder)?;
            encoder.finish()?
        }
        Compress::Gzip => {
            let mut encoder = flate2::write::GzEncoder::new(output, flate2::Compression::default());
            std::io::copy(&mut input, &mut encoder)?;
            encoder.finish()?
        }
        Compress::Off => output,
    };

    output.sync_all()
}

/// Remove the unfinished archives among `files` that nothing is writing
/// any more. The archive each was made from is still there, whole.
fn remove_interrupted(files: impl IntoIterator<Item = PathBuf>, now: SystemTime) {
    for path in files {
        let old = std::fs::metadata(&path)
            .and_then(|metadata| metadata.modified())
            .is_ok_and(|modified| {
                now.duration_since(modified)
                    .is_ok_and(|age| age >= INTERRUPTED_AFTER)
            });

        if !old {
            continue;
        }

        match std::fs::remove_file(&path) {
            Ok(()) => {
                tracing::info!(path = %path.display(), "removed a log archive whose compression was interrupted");
            }
            Err(error) => {
                tracing::warn!(%error, path = %path.display(), "removing an unfinished log archive failed");
            }
        }
    }
}

/// What the policy says to remove, as `muructl logs prune` takes it:
/// the archives beyond the newest `keep`, and those last written before
/// `max_age` ago.
fn rules(policy: &Policy, now: SystemTime) -> crate::log_files::PruneRules {
    crate::log_files::PruneRules {
        keep: policy
            .keep
            .map(|keep| u32::try_from(keep).unwrap_or(u32::MAX)),
        older_than: policy.max_age.and_then(|age| now.checked_sub(age)),
        orphaned: false,
    }
}

/// Remove the archives of the log at `base` that the policy no longer
/// keeps: those beyond the newest `keep`, by name, which sorts by time
/// since the stamp leads, and those older than `max_age`, by when they
/// were last written, as `muructl logs prune` judges both (issue 1260).
/// Returns what was removed, named within the log's directory. What an
/// interrupted compression of the log left goes too, and is not among
/// them, since it is no archive.
fn prune(base: &Path, policy: &Policy, now: SystemTime) -> Vec<pb::PrunedFile> {
    let (Some(directory), Some(name)) = (
        base.parent(),
        base.file_name()
            .map(|name| name.to_string_lossy().into_owned()),
    ) else {
        return Vec::new();
    };

    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };

    let entries: Vec<std::fs::DirEntry> = entries.flatten().collect();

    remove_interrupted(
        entries
            .iter()
            .filter(|entry| {
                crate::log_files::partial_base(&entry.file_name().to_string_lossy())
                    == Some(name.as_str())
            })
            .map(std::fs::DirEntry::path),
        now,
    );

    let mut archives: Vec<crate::log_files::Archive> = entries
        .into_iter()
        .filter_map(|entry| {
            let candidate = entry.file_name().into_string().ok()?;
            let metadata = entry.metadata().ok()?;
            let archived = crate::log_files::archive_base(&candidate) == Some(name.as_str());

            (archived && metadata.is_file()).then(|| crate::log_files::Archive {
                name: candidate,
                size: metadata.len(),
                modified: metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                orphaned: false,
            })
        })
        .collect();
    archives.sort_by(|a, b| a.name.cmp(&b.name));

    let log = crate::log_files::LogFile {
        name,
        kind: crate::log_files::Kind::Release,
        app: String::new(),
        release: String::new(),
        hosts: Vec::new(),
        size: 0,
        present: true,
        modified: SystemTime::UNIX_EPOCH,
        archives,
        orphaned: false,
    };

    let mut planned = crate::log_files::plan_prune(&[log], &rules(policy, now), None);
    crate::log_files::carry_out_prune(directory, &mut planned);
    removed_of(planned)
}

/// Remove the archives the policy no longer keeps of every log in the
/// log directory (issue 1260), as the daemon does when it starts and
/// once an hour, since a log that is not written is not rotated and its
/// archives must still age out. A command's runs' files are left, as
/// `muructl logs prune` leaves them. What an interrupted compression left
/// of any log goes too. Returns the archives removed, named within the
/// log directory.
pub fn prune_all(directory: &Path, policy: &Policy, now: SystemTime) -> Vec<pb::PrunedFile> {
    let _archives = ARCHIVES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    match crate::log_files::partials(directory) {
        Ok(partials) => remove_interrupted(partials, now),
        Err(error) => {
            tracing::warn!(%error, "looking for unfinished log archives failed");
        }
    }

    let logs = match crate::log_files::list(directory, None) {
        Ok(logs) => logs,
        Err(error) => {
            tracing::warn!(%error, "reading the log directory to prune it failed");
            return Vec::new();
        }
    };

    let mut planned = crate::log_files::plan_prune(&logs, &rules(policy, now), None);
    crate::log_files::carry_out_prune(directory, &mut planned);
    removed_of(planned)
}

/// The planned files that were removed, with a warning for each that
/// could not be.
fn removed_of(planned: Vec<pb::PrunedFile>) -> Vec<pb::PrunedFile> {
    let (removed, failed): (Vec<_>, Vec<_>) =
        planned.into_iter().partition(|file| file.error.is_empty());

    for file in failed {
        tracing::warn!(name = %file.name, error = %file.error, "removing a log archive failed");
    }

    removed
}

/// What a `logs.pruned` event says of the archives the daemon removed
/// by its policy: how many, the bytes given back, and how many went for
/// the count and how many for their age.
pub fn pruned_message(removed: &[pb::PrunedFile], policy: &Policy) -> String {
    let bytes: u64 = removed.iter().map(|file| file.size).sum();
    let by_count = removed.iter().filter(|file| file.why == "keep").count();
    let by_age = removed.len() - by_count;
    let mut reasons = Vec::new();

    if let (true, Some(keep)) = (by_count > 0, policy.keep) {
        reasons.push(format!("{by_count} beyond keep = {keep}"));
    }

    if let (true, Some(age)) = (by_age > 0, policy.max_age) {
        reasons.push(format!(
            "{by_age} older than max_age = {}",
            crate::settings::duration_text(age)
        ));
    }

    format!(
        "pruned {} archive{}, freeing {}: {}",
        removed.len(),
        if removed.len() == 1 { "" } else { "s" },
        crate::disk::human_size(bytes),
        reasons.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamps_and_periods_follow_the_clock() {
        let moment = SystemTime::UNIX_EPOCH + Duration::from_secs(1_793_000_000);
        assert_eq!(stamp(moment), "20261026-073320");
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(19_723), (2024, 1, 1));
        let later = moment + Duration::from_secs(3600);
        assert_ne!(period(Every::Hourly, moment), period(Every::Hourly, later));
        assert_eq!(period(Every::Daily, moment), period(Every::Daily, later));
        assert_eq!(period(Every::Off, moment), "");
    }

    #[tokio::test]
    async fn rotating_recreates_the_file_with_its_mode() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("muru-recreate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("a.log");
        std::fs::write(&log, "x").unwrap();
        std::fs::set_permissions(&log, std::fs::Permissions::from_mode(0o640)).unwrap();
        let rotator = Rotator::new(Policy {
            size: None,
            every: Every::Daily,
            keep: Some(2),
            max_age: None,
            compress: Compress::Off,
        });
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_793_000_000);
        let archive = rotator.rotate(&log, now).unwrap();
        assert!(archive.is_file());
        assert_eq!(std::fs::read(&log).unwrap(), b"");
        assert_eq!(
            std::fs::metadata(&log).unwrap().permissions().mode() & 0o777,
            0o640
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_is_due_by_size_or_by_a_change_of_period() {
        let dir = std::env::temp_dir().join(format!("muru-rotate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("a.log");
        std::fs::write(&log, "x".repeat(10)).unwrap();
        let mut rotator = Rotator::new(Policy {
            size: Some(20),
            every: Every::Hourly,
            keep: Some(2),
            max_age: None,
            compress: Compress::Off,
        });
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_793_000_000);
        assert!(!rotator.due(&log, now), "first sight only notes the period");
        std::fs::write(&log, "x".repeat(25)).unwrap();
        assert!(rotator.due(&log, now), "over the size");
        std::fs::write(&log, "x".repeat(5)).unwrap();
        assert!(
            rotator.due(&log, now + Duration::from_secs(3600)),
            "a new hour"
        );
        assert!(!rotator.due(&log, now + Duration::from_secs(3601)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_restart_carries_the_period_so_a_file_rotates_once() {
        let dir = std::env::temp_dir().join(format!("muru-restart-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("a.log");
        let empty = dir.join("empty.log");
        let new = dir.join("new.log");
        std::fs::write(&log, "x").unwrap();
        std::fs::write(&empty, "").unwrap();
        let policy = Policy {
            size: None,
            every: Every::Daily,
            keep: Some(2),
            max_age: None,
            compress: Compress::Off,
        };
        let day_one = SystemTime::UNIX_EPOCH + Duration::from_secs(1_793_000_000);
        let day_two = day_one + Duration::from_secs(86_400);

        // A daemon sees both files, stops, and one the next day carries
        // on from what the first recorded.

        let mut first = Rotator::new(policy.clone());
        assert!(!first.due(&log, day_one));
        assert!(!first.due(&empty, day_one));
        let records = first.take_changed();
        assert_eq!(records.len(), 2);

        let mut second = Rotator::restored(policy, records);
        assert!(second.due(&log, day_two), "left over from yesterday");
        assert!(!second.due(&empty, day_two), "nothing to rotate");

        // The change is recorded, so another start the same day and a
        // later check of this one leave the file alone.

        let records = second.take_changed();
        assert_eq!(records.len(), 2);
        assert!(!second.due(&log, day_two + Duration::from_secs(60)));
        assert!(second.take_changed().is_empty());

        let mut third = Rotator::restored(second.policy().clone(), records);
        assert!(!third.due(&log, day_two + Duration::from_secs(120)));

        // A file with no record only notes its period, as it always has.

        std::fs::write(&new, "x").unwrap();
        assert!(!third.due(&new, day_two));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_second_rotation_within_a_second_gets_an_archive_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("a.log");
        std::fs::write(&log, "one").unwrap();
        let rotator = Rotator::new(Policy {
            size: None,
            every: Every::Off,
            keep: Some(5),
            max_age: None,
            compress: Compress::Off,
        });
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_793_000_000);
        let first = rotator.rotate_in_place_now(&log, now).unwrap();
        std::fs::write(&log, "two").unwrap();
        let second = rotator.rotate_in_place_now(&log, now).unwrap();
        assert_ne!(first, second);
        assert_eq!(std::fs::read(&first).unwrap(), b"one");
        assert_eq!(std::fs::read(&second).unwrap(), b"two");
    }

    #[test]
    fn a_compressed_archive_is_whole_and_keeps_the_logs_mode() {
        use std::io::Read;
        use std::os::unix::fs::PermissionsExt;

        for (how, suffix) in [(Compress::Gzip, "gz"), (Compress::Zstd, "zst")] {
            let dir = tempfile::tempdir().unwrap();
            let archive = dir.path().join("a.log.20260101-000000");
            std::fs::write(&archive, "a line\n".repeat(1000)).unwrap();
            std::fs::set_permissions(&archive, std::fs::Permissions::from_mode(0o600)).unwrap();

            let finished = compress(&archive, how).unwrap();
            let name = format!("a.log.20260101-000000.{suffix}");
            assert_eq!(names(dir.path()), [name.as_str()]);
            let mode = std::fs::metadata(&finished).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);

            let file = std::fs::File::open(&finished).unwrap();
            let mut text = String::new();

            match how {
                Compress::Gzip => flate2::read::GzDecoder::new(file)
                    .read_to_string(&mut text)
                    .unwrap(),
                _ => zstd::stream::read::Decoder::new(file)
                    .unwrap()
                    .read_to_string(&mut text)
                    .unwrap(),
            };

            assert_eq!(text, "a line\n".repeat(1000));
        }
    }

    #[test]
    fn a_compression_that_fails_leaves_the_archive_and_nothing_else() {
        // A directory has the compressed name, so the last step, the
        // rename to it, cannot be made.

        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("a.log.20260101-000000");
        std::fs::write(&archive, "a line\n").unwrap();
        std::fs::create_dir(dir.path().join("a.log.20260101-000000.gz")).unwrap();

        assert!(compress(&archive, Compress::Gzip).is_err());
        assert_eq!(
            names(dir.path()),
            ["a.log.20260101-000000", "a.log.20260101-000000.gz"]
        );
        assert_eq!(std::fs::read(&archive).unwrap(), b"a line\n");
    }

    #[test]
    fn what_an_interrupted_compression_left_is_removed_once_it_is_old() {
        let dir = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        let services = dir.path().join("apps/shop/services");
        std::fs::create_dir_all(&services).unwrap();

        let partial = |directory: &Path, name: &str, age: Duration| {
            let file = std::fs::File::create(directory.join(name)).unwrap();
            file.set_modified(now - age).unwrap();
        };
        let old = INTERRUPTED_AFTER * 2;
        partial(dir.path(), "b.log.20260101-000000.zst.partial", old);
        partial(
            dir.path(),
            "b.log.20260102-000000.zst.partial",
            Duration::ZERO,
        );
        partial(dir.path(), "other.log.20260101-000000.gz.partial", old);
        partial(dir.path(), "notes.partial", old);
        partial(&services, "mail.log.20260101-000000.gz.partial", old);
        std::fs::write(dir.path().join("b.log.20260101-000000"), "whole").unwrap();

        // After a rotation, those of the log; one still being written
        // stays, and so does the archive the old one was made from.

        let policy = keeping(Some(5), None);
        assert!(prune(&dir.path().join("b.log"), &policy, now).is_empty());
        assert_eq!(
            names(dir.path()),
            [
                "apps",
                "b.log.20260101-000000",
                "b.log.20260102-000000.zst.partial",
                "notes.partial",
                "other.log.20260101-000000.gz.partial",
            ]
        );

        // At the daemon's start and each hour, those of every log, and
        // no file that is not an archive's.

        assert!(prune_all(dir.path(), &policy, now).is_empty());
        assert_eq!(
            names(dir.path()),
            [
                "apps",
                "b.log.20260101-000000",
                "b.log.20260102-000000.zst.partial",
                "notes.partial",
            ]
        );
        assert!(names(&services).is_empty());
    }

    /// A policy that keeps `keep` archives and those younger than
    /// `max_age`.
    fn keeping(keep: Option<usize>, max_age: Option<Duration>) -> Policy {
        Policy {
            size: None,
            every: Every::Daily,
            keep,
            max_age,
            compress: Compress::Off,
        }
    }

    /// A log `b.log` with four archives last written 4, 3, 2 and 1 days
    /// before `now`, and another log's archive.
    fn four_archives(directory: &Path, now: SystemTime) -> PathBuf {
        let day = Duration::from_secs(86_400);

        for (name, age) in [
            ("b.log.20260101-000000.zst", 4),
            ("b.log.20260102-000000.zst", 3),
            ("b.log.20260103-000000.gz", 2),
            ("b.log.20260104-000000", 1),
            ("other.log.20260101-000000", 4),
        ] {
            let file = std::fs::File::create(directory.join(name)).unwrap();
            file.set_len(10).unwrap();
            file.set_modified(now - day * age).unwrap();
        }

        std::fs::write(directory.join("b.log"), "current").unwrap();
        directory.join("b.log")
    }

    /// The files of a directory, by name.
    fn names(directory: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(directory)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn pruning_keeps_the_newest_archives() {
        let dir = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        let log = four_archives(dir.path(), now);
        let policy = keeping(Some(2), None);
        let removed = prune(&log, &policy, now);
        assert_eq!(
            names(dir.path()),
            [
                "b.log",
                "b.log.20260103-000000.gz",
                "b.log.20260104-000000",
                "other.log.20260101-000000"
            ]
        );
        assert_eq!(
            pruned_message(&removed, &policy),
            "pruned 2 archives, freeing 20B: 2 beyond keep = 2"
        );
    }

    #[test]
    fn archives_go_for_their_age_or_the_count_whichever_removes_them_first() {
        // Issue 1260: with an age alone there is no limit by count.

        let day = Duration::from_secs(86_400);
        let now = SystemTime::now();
        let dir = tempfile::tempdir().unwrap();
        let log = four_archives(dir.path(), now);
        assert!(prune(&log, &keeping(None, Some(day * 5)), now).is_empty());
        let policy = keeping(None, Some(day * 7 / 2));
        let removed = prune(&log, &policy, now);
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].name, "b.log.20260101-000000.zst");
        assert_eq!(
            pruned_message(&removed, &policy),
            "pruned 1 archive, freeing 10B: 1 older than max_age = 84h"
        );

        // With both, the count takes the oldest and the age what is
        // left that is too old; another log's archives are its own.

        let policy = keeping(Some(2), Some(day * 3 / 2));
        let removed = prune(&log, &policy, now);
        let why: Vec<(&str, &str)> = removed
            .iter()
            .map(|file| (file.name.as_str(), file.why.as_str()))
            .collect();
        assert_eq!(
            why,
            [
                ("b.log.20260102-000000.zst", "keep"),
                ("b.log.20260103-000000.gz", "older_than")
            ]
        );
        assert_eq!(
            pruned_message(&removed, &policy),
            "pruned 2 archives, freeing 20B: 1 beyond keep = 2, 1 older than max_age = 36h"
        );
        assert_eq!(
            names(dir.path()),
            [
                "b.log",
                "b.log.20260104-000000",
                "other.log.20260101-000000"
            ]
        );

        // Every log of the directory, as at the daemon's start and each
        // hour.

        let removed = prune_all(dir.path(), &policy, now);
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].name, "other.log.20260101-000000");
        assert_eq!(names(dir.path()), ["b.log", "b.log.20260104-000000"]);
    }

    #[test]
    fn the_table_gives_the_count_the_age_or_both() {
        let policy = |text: &str| {
            let table: muru_config::Logs = toml::from_str(text).unwrap();
            Policy::from_table(Some(&table))
        };
        let week = Some(Duration::from_secs(7 * 86_400));

        let neither = policy("").unwrap().unwrap();
        assert_eq!((neither.keep, neither.max_age), (Some(14), None));
        let age = policy("max_age = '7d'").unwrap().unwrap();
        assert_eq!((age.keep, age.max_age), (None, week));
        let both = policy("max_age = '7d'\nkeep = 30").unwrap().unwrap();
        assert_eq!((both.keep, both.max_age), (Some(30), week));
        assert!(policy("max_age = '0s'").is_err());
        assert!(policy("max_age = 'a week'").is_err());

        // External rotation takes none of the keys that say how the
        // daemon rotates or what it keeps.

        assert_eq!(
            policy("rotate = 'external'\nreopen_on_rename = false").unwrap(),
            None
        );
        assert_eq!(
            policy("rotate = 'external'\nmax_age = '7d'")
                .unwrap_err()
                .to_string(),
            "[logs] rotate = \"external\" leaves rotating the logs, and what is kept of them, \
             to whatever rotates them, so max_age cannot be set with it: remove it"
        );
        assert!(
            policy("rotate = 'external'\nsize = '1MB'\nkeep = 3")
                .unwrap_err()
                .to_string()
                .contains("so size, keep cannot be set with it: remove them")
        );
    }
}
