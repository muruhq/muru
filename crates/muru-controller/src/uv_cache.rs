//! The uv caches the daemon builds environments with, one for each user
//! releases run as, and how they are kept within bounds (design
//! specification section 8.2, issue 1257). Only `uv cache clean` and `uv
//! cache prune` change a cache; what is here reads it, decides and runs
//! them.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use muru_provision::{Isolation, Uv};

use crate::disk::Measure;

pub use muru_config::UvCacheMode as Mode;

/// The directory of the caches in the state directory, one in it for
/// each user.
pub const DIR: &str = "uv-cache";

/// What the name of the cache of one build starts with (`per-build`),
/// beside the environment being built.
pub const BUILD_PREFIX: &str = ".uv-cache-";

/// The start of the key the store keeps the time of a cache's last
/// whole clean under (`Store::node_value`), before the cache's name.
pub const CLEANED: &str = "uv_cache_cleaned:";

/// The most package names an event lists before it counts the rest.
const NAMED: usize = 12;

/// The most package names given to one `uv cache clean`.
const BATCH: usize = 200;

/// `[daemon.uv_cache]` as the daemon uses it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Settings {
    /// What happens to a cache between builds.
    pub mode: Mode,
    /// Whether the file states the mode.
    pub mode_stated: bool,
    /// The most bytes only a cache may hold before it is cleaned whole.
    pub max_size: Option<u64>,
    /// The longest a cache goes without a whole clean.
    pub max_age: Option<Duration>,
}

impl Settings {
    /// The settings a table gives, with the defaults for what it leaves
    /// out. A cache of one build has nothing to bound, so the limits
    /// are refused with `per-build`.
    pub fn from_table(table: Option<&muru_config::UvCache>) -> Result<Self, String> {
        let Some(table) = table else {
            return Ok(Self::default());
        };

        let settings = Self {
            mode: table.mode.unwrap_or_default(),
            mode_stated: table.mode.is_some(),
            max_size: table
                .max_size
                .as_deref()
                .map(muru_config::parse_size)
                .transpose()
                .map_err(|error| format!("[daemon.uv_cache] max_size: {error}"))?,
            max_age: table
                .max_age
                .as_deref()
                .map(muru_config::parse_duration)
                .transpose()
                .map_err(|error| format!("[daemon.uv_cache] max_age: {error}"))?,
        };

        if settings.max_age.is_some_and(|age| age.is_zero()) {
            return Err("[daemon.uv_cache] max_age must be more than 0".to_owned());
        }

        for (key, set) in [
            ("max_size", settings.max_size.is_some()),
            ("max_age", settings.max_age.is_some()),
        ] {
            if set && settings.mode == Mode::PerBuild {
                return Err(format!(
                    "[daemon.uv_cache] mode = \"per-build\" gives each build a cache that is \
                     removed when the build ends, so {key} cannot be set with it: remove it"
                ));
            }
        }

        Ok(settings)
    }

    /// The lines `muructl deployment show --effective` gives for the
    /// table, each with whether the daemon's file states it.
    pub fn layers(&self) -> Vec<String> {
        let layer = crate::settings::node_layer;

        vec![
            format!(
                "node: [daemon.uv_cache] mode = {} ({})",
                self.mode.as_str(),
                layer(self.mode_stated)
            ),
            format!(
                "node: [daemon.uv_cache] max_size = {} ({})",
                self.max_size
                    .map_or_else(|| "none".to_owned(), muru_config::format_size),
                layer(self.max_size.is_some())
            ),
            format!(
                "node: [daemon.uv_cache] max_age = {} ({})",
                self.max_age
                    .map_or_else(|| "none".to_owned(), crate::settings::duration_text),
                layer(self.max_age.is_some())
            ),
        ]
    }

    /// Whether builds share a cache that persists between them.
    pub fn persists(&self) -> bool {
        self.mode != Mode::PerBuild
    }
}

/// The packages a lock names, each with its version.
pub type Packages = BTreeSet<(String, String)>;

/// The packages a `uv.lock` names with a version. A lock that cannot be
/// read as one names none.
pub fn lock_packages(text: &str) -> Packages {
    #[derive(serde::Deserialize)]
    struct Lock {
        #[serde(default)]
        package: Vec<Package>,
    }

    #[derive(serde::Deserialize)]
    struct Package {
        name: String,
        #[serde(default)]
        version: Option<String>,
    }

    toml::from_str::<Lock>(text)
        .map(|lock| {
            lock.package
                .into_iter()
                .filter_map(|package| Some((package.name, package.version?)))
                .collect()
        })
        .unwrap_or_default()
}

/// The packages of a lock as the store keeps them.
pub fn to_record(packages: &Packages) -> String {
    serde_json::to_string(packages).unwrap_or_else(|_| "[]".to_owned())
}

/// The packages the store kept of a lock.
pub fn from_record(text: &str) -> Packages {
    serde_json::from_str(text).unwrap_or_default()
}

/// The lock a build on a cache was made from, as the store keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Built {
    /// The application.
    pub app: String,
    /// The release.
    pub release: String,
    /// What its lock named.
    pub packages: Packages,
}

/// Split the builds recorded on a cache into those whose release is
/// gone and those whose release is kept, `live` being the releases
/// there are.
pub fn split(builds: Vec<Built>, live: &BTreeSet<(String, String)>) -> (Vec<Built>, Vec<Built>) {
    builds
        .into_iter()
        .partition(|built| !live.contains(&(built.app.clone(), built.release.clone())))
}

/// The packages to clean from a cache: each one a build whose release
/// is gone named at a version that no build whose release is kept
/// names. A package bumped since or dropped from every kept lock goes;
/// what the kept locks name stays.
pub fn stale(gone: &[Built], kept: &[Built]) -> BTreeSet<String> {
    let named: BTreeSet<&(String, String)> =
        kept.iter().flat_map(|built| &built.packages).collect();

    gone.iter()
        .flat_map(|built| &built.packages)
        .filter(|package| !named.contains(package))
        .map(|(name, _)| name.clone())
        .collect()
}

/// What a cache takes: the bytes of the files only it holds, which a
/// clean gives back, and of those an environment shares through a hard
/// link, which stay while the environment does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sizes {
    /// The bytes of files with no link outside the cache.
    pub only: u64,
    /// The bytes of files linked from outside the cache too.
    pub shared: u64,
}

/// Measure a cache by walking it and reading each file's link count,
/// with no knowledge of how uv lays it out.
pub fn sizes(cache: &Path) -> Sizes {
    let mut measure = Measure::default();
    measure.add(cache);
    let total = measure.total();

    Sizes {
        only: total.freed,
        shared: total.used.saturating_sub(total.freed),
    }
}

/// Whether a cache that holds `only` bytes of its own is over
/// `max_size`.
pub fn over(only: u64, max_size: Option<u64>) -> bool {
    max_size.is_some_and(|max| only > max)
}

/// Whether a cache last cleaned whole at `cleaned_unix_ms` is due a
/// whole clean at `now_unix_ms` under `max_age`.
pub fn due(cleaned_unix_ms: u64, now_unix_ms: u64, max_age: Duration) -> bool {
    now_unix_ms.saturating_sub(cleaned_unix_ms) > max_age.as_millis() as u64
}

/// How a cache was cleaned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum How {
    /// The packages named, by what the locks of kept releases name, and
    /// then `uv cache prune`.
    Packages(BTreeSet<String>),
    /// All of it.
    Whole,
}

impl How {
    /// How it was cleaned, as an event and a listing say it.
    pub fn describe(&self) -> String {
        match self {
            Self::Whole => "whole".to_owned(),
            Self::Packages(names) if names.is_empty() => "unused entries".to_owned(),
            Self::Packages(names) => {
                let shown: Vec<&str> = names.iter().take(NAMED).map(String::as_str).collect();

                let more = match names.len().saturating_sub(NAMED) {
                    0 => String::new(),
                    more => format!(" and {more} more"),
                };

                format!(
                    "the package{} {}{more} by lock",
                    if names.len() == 1 { "" } else { "s" },
                    shown.join(", ")
                )
            }
        }
    }
}

/// Why a cache was cleaned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// Releases were removed.
    Removed,
    /// What only it held was over `max_size`: the bytes it held and the
    /// limit.
    MaxSize(u64, u64),
    /// Its last whole clean was longer ago than `max_age`.
    MaxAge(Duration),
    /// `muructl cache prune daemon --uv` asked.
    ByHand,
}

impl Why {
    /// The reason as an event's message ends with it.
    pub fn describe(&self) -> String {
        match self {
            Self::Removed => "after releases were removed".to_owned(),
            Self::MaxSize(only, max) => format!(
                "since it held {} of its own, over max_size = {}",
                crate::disk::human_size(*only),
                muru_config::format_size(*max)
            ),
            Self::MaxAge(age) => format!(
                "since its last whole clean was over max_age = {} ago",
                crate::settings::duration_text(*age)
            ),
            Self::ByHand => "by hand".to_owned(),
        }
    }
}

/// The message of the `cache.pruned` event of a clean that gave back
/// `freed` bytes.
pub fn cleaned_message(how: &How, freed: u64, why: &Why) -> String {
    format!(
        "cleaned {}, giving back {}, {}",
        how.describe(),
        crate::disk::human_size(freed),
        why.describe()
    )
}

/// A lock for each cache, shared by the builds that use it and held
/// alone by a clean: a clean waits for the builds using the cache to
/// end, and a build waits for a clean under way.
#[derive(Debug, Default)]
pub struct Locks(Mutex<HashMap<String, Arc<tokio::sync::RwLock<()>>>>);

impl Locks {
    /// The lock of the cache `name`.
    pub fn of(&self, name: &str) -> Arc<tokio::sync::RwLock<()>> {
        Arc::clone(
            self.0
                .lock()
                .expect("uv cache locks poisoned")
                .entry(name.to_owned())
                .or_default(),
        )
    }
}

/// The names of the caches in a state directory, sorted.
pub fn names(state: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(state.join(DIR)) else {
        return Vec::new();
    };

    let mut names: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| !name.starts_with('.'))
        .collect();
    names.sort();
    names
}

/// Where the cache of one build of a release goes (`per-build`): beside
/// the environment, so that it is on the environment's file system and
/// uv can hard-link from it.
pub fn build_dir(environment: &Path) -> PathBuf {
    let id = environment
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();

    environment.with_file_name(format!("{BUILD_PREFIX}{id}"))
}

/// Remove the caches of single builds that a daemon which stopped while
/// building left beside the environments in a state directory.
pub fn remove_left_builds(state: &Path) {
    let Ok(apps) = std::fs::read_dir(state.join("envs")) else {
        return;
    };

    for app in apps.flatten() {
        let Ok(entries) = std::fs::read_dir(app.path()) else {
            continue;
        };

        for entry in entries.flatten() {
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(BUILD_PREFIX)
            {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
}

/// Whom uv runs as to clean a cache: the cache's owner when the daemon
/// is root and the owner is not, since a cache is the release user's
/// and what uv writes in it must stay that user's.
fn owner(cache: &Path) -> Option<crate::host::Identity> {
    use std::os::unix::fs::MetadataExt;

    let metadata = std::fs::metadata(cache).ok()?;

    (crate::host::Identity::can_switch() && metadata.uid() != 0).then(|| crate::host::Identity {
        uid: metadata.uid(),
        gid: metadata.gid(),
        umask: None,
    })
}

/// Run `uv cache` with `arguments` on a cache, as its owner. It is
/// never given `--force`: uv refuses a cache in use, and that is an
/// error here.
fn run(uv: &Uv, isolation: &Isolation, cache: &Path, arguments: &[&str]) -> Result<(), String> {
    let mut command = uv.command(isolation);
    command.arg("cache").args(arguments);
    let identity = owner(cache);

    if let Some(identity) = identity {
        command.envs(identity.account());
    }

    crate::host::own_session_std(&mut command, identity);

    let what = format!(
        "uv cache {}",
        arguments.first().copied().unwrap_or_default()
    );
    let output = command
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|error| format!("{what} could not be run: {error}"))?;

    if output.status.success() {
        return Ok(());
    }

    let said = String::from_utf8_lossy(&output.stderr);
    let last = said
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .unwrap_or_default()
        .trim();

    Err(format!("{what} failed ({}): {last}", output.status))
}

/// Clean a cache as `how` says and return the bytes given back: those
/// of the files whose last link went, by the cache measured before and
/// after, which is not the figure uv prints.
pub fn clean(uv: &Uv, isolation: &Isolation, cache: &Path, how: &How) -> Result<u64, String> {
    let before = sizes(cache).only;

    match how {
        How::Whole => run(uv, isolation, cache, &["clean"])?,
        How::Packages(names) => {
            let names: Vec<&str> = names.iter().map(String::as_str).collect();

            for batch in names.chunks(BATCH) {
                let mut arguments = vec!["clean"];
                arguments.extend(batch);
                run(uv, isolation, cache, &arguments)?;
            }

            run(uv, isolation, cache, &["prune"])?;
        }
    }

    Ok(before.saturating_sub(sizes(cache).only))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packages(pairs: &[(&str, &str)]) -> Packages {
        pairs
            .iter()
            .map(|(name, version)| ((*name).to_owned(), (*version).to_owned()))
            .collect()
    }

    fn built(release: &str, pairs: &[(&str, &str)]) -> Built {
        Built {
            app: "shop".to_owned(),
            release: release.to_owned(),
            packages: packages(pairs),
        }
    }

    fn table(text: &str) -> Result<Settings, String> {
        let table: muru_config::UvCache = toml::from_str(text).unwrap();
        Settings::from_table(Some(&table))
    }

    #[test]
    fn a_lock_names_its_packages_with_their_versions() {
        let lock = r#"
version = 1
requires-python = ">=3.12"

[[package]]
name = "idna"
version = "3.7"
source = { registry = "https://pypi.org/simple" }

[[package]]
name = "six"
version = "1.16.0"
source = { git = "https://example.com/six?rev=1.16.0#65486e4" }

[[package]]
name = "shop"
source = { virtual = "." }
"#;

        assert_eq!(
            lock_packages(lock),
            packages(&[("idna", "3.7"), ("six", "1.16.0")])
        );
        assert_eq!(
            from_record(&to_record(&lock_packages(lock))),
            lock_packages(lock)
        );
        assert!(lock_packages("not a lock [").is_empty());
        assert!(from_record("not json").is_empty());
    }

    #[test]
    fn a_package_goes_when_no_kept_lock_names_the_version_a_removed_one_did() {
        let gone = [
            built(
                "r1",
                &[("idna", "3.6"), ("six", "1.16.0"), ("docopt", "0.6.2")],
            ),
            built("r2", &[("idna", "3.7"), ("six", "1.16.0")]),
        ];
        let kept = [built(
            "r3",
            &[("idna", "3.7"), ("six", "1.16.0"), ("attrs", "24.1")],
        )];

        // idna was bumped since r1 and docopt dropped; six is as the
        // kept lock names it, and attrs was never in a removed one.

        assert_eq!(
            stale(&gone, &kept),
            ["docopt", "idna"].map(str::to_owned).into_iter().collect()
        );
        assert!(stale(&[], &kept).is_empty());
        assert_eq!(stale(&gone, &[]).len(), 3);

        // The builds recorded are split by which releases are left.

        let live = [("shop".to_owned(), "r3".to_owned())].into_iter().collect();
        let (removed, left) = split(gone.iter().chain(&kept).cloned().collect(), &live);
        assert_eq!((removed.len(), left.len()), (2, 1));
        assert_eq!(left[0].release, "r3");
    }

    #[test]
    fn a_cache_is_measured_by_the_link_counts_of_its_files() {
        let directory = tempfile::tempdir().unwrap();
        let cache = directory.path().join("uv-cache/daemon");
        let environment = directory.path().join("envs/shop/r1");
        std::fs::create_dir_all(cache.join("wheels")).unwrap();
        std::fs::create_dir_all(&environment).unwrap();
        std::fs::write(cache.join("wheels/old.py"), vec![1u8; 64 * 1024]).unwrap();
        std::fs::write(cache.join("wheels/used.py"), vec![2u8; 256 * 1024]).unwrap();
        std::fs::hard_link(cache.join("wheels/used.py"), environment.join("used.py")).unwrap();

        let measured = sizes(&cache);
        assert!(
            measured.only >= 64 * 1024 && measured.only < 256 * 1024,
            "{measured:?}"
        );
        assert!(measured.shared >= 256 * 1024, "{measured:?}");

        // With the environment gone the file is the cache's alone.

        std::fs::remove_dir_all(&environment).unwrap();
        assert_eq!(sizes(&cache).shared, 0);
        assert!(sizes(&cache).only >= 320 * 1024);
        assert_eq!(sizes(&directory.path().join("none")), Sizes::default());
    }

    #[test]
    fn the_size_and_the_age_say_when_a_cache_is_cleaned_whole() {
        assert!(!over(5 << 30, None));
        assert!(!over(1 << 30, Some(1 << 30)));
        assert!(over((1 << 30) + 1, Some(1 << 30)));

        let day = Duration::from_secs(86_400);
        assert!(!due(1_000, 1_000 + 86_400_000, day));
        assert!(due(1_000, 1_001 + 86_400_000, day));
        assert!(!due(5_000, 1_000, day), "a clock set back cleans nothing");
    }

    #[test]
    fn the_table_gives_the_settings_and_refuses_limits_on_a_cache_per_build() {
        assert_eq!(Settings::from_table(None).unwrap(), Settings::default());
        assert_eq!(
            Settings::default().layers(),
            [
                "node: [daemon.uv_cache] mode = keep (default)",
                "node: [daemon.uv_cache] max_size = none (default)",
                "node: [daemon.uv_cache] max_age = none (default)"
            ]
        );

        let set = table("mode = 'prune'\nmax_size = '1GB'\nmax_age = '30d'\n").unwrap();
        assert_eq!(set.mode, Mode::Prune);
        assert_eq!(set.max_size, Some(1 << 30));
        assert_eq!(set.max_age, Some(Duration::from_secs(30 * 86_400)));
        assert_eq!(
            set.layers(),
            [
                "node: [daemon.uv_cache] mode = prune (daemon configuration)",
                "node: [daemon.uv_cache] max_size = 1GB (daemon configuration)",
                "node: [daemon.uv_cache] max_age = 30d (daemon configuration)"
            ]
        );

        assert!(table("mode = 'per-build'\n").unwrap().mode == Mode::PerBuild);
        assert!(
            table("mode = 'per-build'\nmax_size = '1GB'\n")
                .unwrap_err()
                .contains("so max_size cannot be set with it: remove it")
        );
        assert!(
            table("mode = 'per-build'\nmax_age = '1d'\n")
                .unwrap_err()
                .contains("so max_age cannot be set with it")
        );
        assert!(
            table("max_size = 'big'\n")
                .unwrap_err()
                .starts_with("[daemon.uv_cache] max_size: ")
        );
    }

    #[test]
    fn a_clean_says_how_it_cleaned_what_it_gave_back_and_why() {
        let names: BTreeSet<String> = ["idna", "six"].map(str::to_owned).into_iter().collect();

        assert_eq!(
            cleaned_message(&How::Packages(names), 3 << 20, &Why::Removed),
            "cleaned the packages idna, six by lock, giving back 3.0MB, after releases were \
             removed"
        );
        assert_eq!(
            cleaned_message(&How::Whole, 2 << 30, &Why::MaxSize(2 << 30, 1 << 30)),
            "cleaned whole, giving back 2.0GB, since it held 2.0GB of its own, over max_size = \
             1GB"
        );
        assert_eq!(
            cleaned_message(
                &How::Whole,
                1 << 20,
                &Why::MaxAge(Duration::from_secs(30 * 86_400))
            ),
            "cleaned whole, giving back 1.0MB, since its last whole clean was over max_age = 30d \
             ago"
        );

        let many: BTreeSet<String> = (0..15).map(|number| format!("p{number:02}")).collect();
        assert!(
            How::Packages(many)
                .describe()
                .ends_with("p11 and 3 more by lock")
        );
        assert_eq!(How::Packages(BTreeSet::new()).describe(), "unused entries");
    }

    #[test]
    fn the_cache_of_one_build_is_beside_its_environment() {
        let directory = tempfile::tempdir().unwrap();
        let state = directory.path();
        let environment = state.join("envs/shop/r2");
        let cache = build_dir(&environment);
        assert_eq!(cache, state.join("envs/shop/.uv-cache-r2"));

        std::fs::create_dir_all(cache.join("wheels")).unwrap();
        std::fs::create_dir_all(&environment).unwrap();
        std::fs::create_dir_all(state.join("uv-cache/daemon")).unwrap();
        std::fs::create_dir_all(state.join("uv-cache/.hidden")).unwrap();
        remove_left_builds(state);
        assert!(!cache.exists() && environment.exists());
        assert_eq!(names(state), ["daemon"]);
    }
}
