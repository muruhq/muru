//! Secret stores (design specification section 10.8): a release's
//! environment refers to a secret by store and key, and the daemon
//! resolves the value when the release starts, from a directory of files
//! readable only by the daemon, from the daemon's own environment, or
//! from a command. Values are held only as long as needed and never
//! recorded, exported, logged or passed on a command line.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Where a store's values come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// A directory of files, one per key.
    File(PathBuf),
    /// Variables of the daemon's own environment.
    Env,
    /// A command that prints the value for a key. Each of its words is
    /// a template that takes `${store:key}`, the key, and nothing else
    /// (section 8.7.2).
    Exec {
        /// The command and its arguments.
        command: Vec<String>,
        /// How long it may take.
        timeout: Duration,
    },
}

/// A named store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Store {
    /// The store's name, as references use it.
    pub name: String,
    /// Where its values come from.
    pub kind: Kind,
}

/// The longest value a secret may have, in bytes: more than a
/// certificate chain with its key, and far less than would fill the
/// environment a process starts with.
pub const MAX_VALUE: usize = 64 * 1024;

impl Store {
    /// The stores a daemon's `[secrets.store.NAME]` tables declare; a
    /// file store without a path lives under `secrets_dir`.
    pub fn from_document(
        document: &muru_config::Document,
        secrets_dir: &Path,
    ) -> anyhow::Result<Vec<Self>> {
        let Some(secrets) = &document.secrets else {
            return Ok(Vec::new());
        };
        let mut stores = Vec::new();

        for (name, table) in &secrets.store {
            anyhow::ensure!(
                crate::model::valid_name(name),
                "[secrets.store.{name}]: not a valid store name"
            );

            let kind = match table.kind.as_str() {
                "file" => Kind::File(
                    table
                        .path
                        .as_ref()
                        .map(PathBuf::from)
                        .unwrap_or_else(|| secrets_dir.join(name)),
                ),
                "env" => Kind::Env,
                "exec" => {
                    anyhow::ensure!(
                        !table.command.is_empty(),
                        "[secrets.store.{name}]: an exec store needs a command"
                    );

                    muru_config::templates::check_arguments(
                        muru_config::templates::Scope::STORE,
                        "command",
                        &table.command,
                    )
                    .map_err(|error| anyhow::anyhow!("[secrets.store.{name}] {error}"))?;
                    Kind::Exec {
                        command: table.command.clone(),
                        timeout: match &table.timeout {
                            Some(text) => muru_config::parse_duration(text).map_err(|error| {
                                anyhow::anyhow!("[secrets.store.{name}] timeout: {error}")
                            })?,
                            None => Duration::from_secs(5),
                        },
                    }
                }
                other => anyhow::bail!(
                    "[secrets.store.{name}]: kind must be file, env or exec, not {other:?}"
                ),
            };

            stores.push(Self {
                name: name.clone(),
                kind,
            });
        }

        Ok(stores)
    }

    /// The directory of a file store.
    pub fn directory(&self) -> Option<&Path> {
        match &self.kind {
            Kind::File(directory) => Some(directory),
            Kind::Env | Kind::Exec { .. } => None,
        }
    }

    /// Whether `key` has a value, where that is known without running
    /// anything: a file store's file, a variable of the daemon's
    /// environment. An exec store's command is not run to find out.
    pub fn has_value(&self, key: &str) -> Option<bool> {
        match &self.kind {
            Kind::File(directory) => Some(check_key(key).is_ok() && directory.join(key).is_file()),
            Kind::Env => Some(std::env::var_os(key).is_some()),
            Kind::Exec { .. } => None,
        }
    }

    /// The value for a key, or why there is none; the message never
    /// contains a value.
    pub async fn resolve(&self, key: &str) -> Result<String, String> {
        match &self.kind {
            Kind::File(directory) => {
                if check_key(key).is_err() {
                    return Err(format!("secret {}/{key}: not a valid key", self.name));
                }

                match tokio::fs::read_to_string(directory.join(key)).await {
                    Ok(text) => Ok(text.trim_end_matches(['\n', '\r']).to_owned()),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(format!(
                        "secret {}/{key}: not found in {}",
                        self.name,
                        directory.display()
                    )),
                    Err(error) => Err(format!("secret {}/{key}: {error}", self.name)),
                }
            }
            Kind::Env => std::env::var(key).map_err(|_| {
                format!(
                    "secret {}/{key}: not in the daemon's environment",
                    self.name
                )
            }),
            Kind::Exec { command, timeout } => {
                // The daemon runs it with no release, so the key is all a
                // word of it may refer to.

                let command = muru_config::templates::arguments(
                    "command",
                    command,
                    &[],
                    &std::collections::BTreeMap::new(),
                    muru_config::templates::References {
                        scope: muru_config::templates::Scope::STORE,
                        names: &muru_config::templates::NoNames,
                        own: &|_, _| Ok(key.to_owned()),
                        secret: &muru_config::templates::no_secret,
                    },
                )
                .map_err(|error| format!("secret {}/{key}: {error}", self.name))?;

                let output = tokio::time::timeout(
                    *timeout,
                    tokio::process::Command::new(&command[0])
                        .args(&command[1..])
                        .stdin(std::process::Stdio::null())
                        .output(),
                )
                .await
                .map_err(|_| {
                    format!(
                        "secret {}/{key}: the command did not finish in {} s",
                        self.name,
                        timeout.as_secs()
                    )
                })?
                .map_err(|error| {
                    format!(
                        "secret {}/{key}: the command could not run: {error}",
                        self.name
                    )
                })?;

                if !output.status.success() {
                    return Err(format!(
                        "secret {}/{key}: the command failed with {}",
                        self.name, output.status
                    ));
                }

                Ok(String::from_utf8_lossy(&output.stdout)
                    .trim_end_matches(['\n', '\r'])
                    .to_owned())
            }
        }
    }
}

/// Why a file store's value was not written or removed. No message
/// holds a value.
#[derive(Debug, thiserror::Error)]
pub enum ValueError {
    /// The key cannot name a value of a file store.
    #[error("{0:?} is not a valid key: a key is not empty, has no / and does not start with a .")]
    InvalidKey(String),
    /// The key has no value to remove.
    #[error("the key {0} has no value")]
    NotFound(String),
    /// No value was given, or nothing but the end of a line.
    #[error("the value is empty")]
    EmptyValue,
    /// The value is longer than a secret may be.
    #[error("the value is {0} bytes, and a secret is at most {MAX_VALUE}")]
    TooLong(usize),
    /// The value is not text a variable or a file of text can hold.
    #[error("the value is not text: it has a NUL byte")]
    NotText,
    /// The store's directory is read-only or not the caller's to write
    /// (issue 1253): a mount with no write access, or a directory
    /// another user keeps. [`ValueError::unwritable`] says it for a
    /// store by name.
    #[error("the directory {} cannot be written: {source}", directory.display())]
    Unwritable {
        /// The store's directory.
        directory: PathBuf,
        /// What the system said.
        source: std::io::Error,
    },
    /// A step on the store's directory failed for another reason.
    #[error("{}: {source}", path.display())]
    Io {
        /// The file or directory the step was on.
        path: PathBuf,
        /// What went wrong.
        source: std::io::Error,
    },
}

impl ValueError {
    /// The error of a step on `path` of the store kept in `directory`:
    /// a refusal for a read-only file system or a lack of permission
    /// (`EROFS`, `EACCES`, `EPERM`) names the directory, which is what
    /// there is to mend, and any other the path it was on.
    fn on(directory: &Path, path: &Path, source: std::io::Error) -> Self {
        use std::io::ErrorKind;

        match source.kind() {
            ErrorKind::ReadOnlyFilesystem | ErrorKind::PermissionDenied => Self::Unwritable {
                directory: directory.to_owned(),
                source,
            },
            _ => Self::Io {
                path: path.to_owned(),
                source,
            },
        }
    }

    /// What to say when the directory of the store `store` cannot be
    /// written by `who` (the daemon's user, or the user running the
    /// command that writes the files itself); none for any other error.
    pub fn unwritable(&self, store: &str, who: &str) -> Option<String> {
        match self {
            Self::Unwritable { directory, source } => Some(format!(
                "the directory of the secret store {store}, {}, cannot be written by {who} \
                 ({source}): Muru sets and removes values only in a directory that user can \
                 write",
                directory.display()
            )),
            _ => None,
        }
    }
}

/// Check that `key` can name a value of a file store: it is not empty,
/// has no `/` and does not start with a `.`, so that it is one file in
/// the store's directory and never a path out of it. Every step that
/// takes a key from outside checks it with this, a removal included
/// (issue 1226).
pub fn check_key(key: &str) -> Result<(), ValueError> {
    if key.is_empty() || key.contains(['/', '\0']) || key.starts_with('.') {
        return Err(ValueError::InvalidKey(key.to_owned()));
    }

    Ok(())
}

/// A secret's value as it is kept (issue 1228): text, with the ends of
/// lines after it removed, not empty and no longer than [`MAX_VALUE`].
/// No message holds any of it.
pub fn check_value(value: &str) -> Result<&str, ValueError> {
    let value = value.trim_end_matches(['\n', '\r']);

    if value.is_empty() {
        return Err(ValueError::EmptyValue);
    }

    if value.len() > MAX_VALUE {
        return Err(ValueError::TooLong(value.len()));
    }

    if value.contains('\0') {
        return Err(ValueError::NotText);
    }

    Ok(value)
}

/// The keys of the file store kept in `directory` that have a value,
/// in order, each with when it was last set in Unix milliseconds. A
/// directory that does not exist has none. No value is read.
pub fn list_values(directory: &Path) -> Result<Vec<(String, u64)>, ValueError> {
    let io = |source| ValueError::Io {
        path: directory.to_owned(),
        source,
    };

    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(io(error)),
    };

    let mut keys = Vec::new();

    for entry in entries {
        let entry = entry.map_err(io)?;

        let Ok(key) = entry.file_name().into_string() else {
            continue;
        };

        // What is no key, a temporary file of a write among it, and
        // what is no file are not values.

        let Ok(metadata) = std::fs::metadata(entry.path()) else {
            continue;
        };

        if check_key(&key).is_err() || !metadata.is_file() {
            continue;
        }

        let set = metadata
            .modified()
            .ok()
            .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |since| since.as_millis() as u64);
        keys.push((key, set));
    }

    keys.sort();
    Ok(keys)
}

/// Set the value of `key` in the file store kept in `directory`, which
/// is made, readable by its owner alone, when it does not exist. A
/// directory that exists keeps its owner's permissions and loses any
/// its group and others have, so one its owner made read-only stays
/// read-only and the write is refused (issue 1253). The key and the
/// value are checked here, for every caller. The value replaces the old
/// one in one step, so a release that reads the key at the same moment
/// gets the old value or the new one, never neither (issue 1243).
pub fn set_value(directory: &Path, key: &str, value: &str) -> Result<(), ValueError> {
    use std::os::unix::fs::PermissionsExt as _;

    check_key(key)?;
    let value = check_value(value)?;
    let io = |path: &Path| {
        let path = path.to_owned();
        move |source| ValueError::on(directory, &path, source)
    };

    let mode = match std::fs::metadata(directory) {
        Ok(found) => found.permissions().mode() & 0o777,
        Err(_) => {
            std::fs::create_dir_all(directory).map_err(io(directory))?;
            0o777
        }
    };

    if mode & 0o077 != 0 {
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(mode & 0o700))
            .map_err(io(directory))?;
    }

    let path = directory.join(key);
    replace_file(&path, value, 0o600).map_err(io(&path))
}

/// Remove the value of `key` from the file store kept in `directory`.
pub fn remove_value(directory: &Path, key: &str) -> Result<(), ValueError> {
    check_key(key)?;
    let path = directory.join(key);

    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Err(ValueError::NotFound(key.to_owned()))
        }
        Err(source) => Err(ValueError::on(directory, &path, source)),
    }
}

/// Write `value` as the file `path` with the permissions `mode`, through
/// a temporary file beside it that is renamed over it, so the file is
/// never missing or half written. The temporary file's name starts with
/// a `.`, which no key does.
fn replace_file(path: &Path, value: &str, mode: u32) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;

    static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let temporary = path.with_file_name(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));

    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&temporary)
        .and_then(|mut file| {
            file.write_all(value.as_bytes())?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&temporary, path));

    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }

    written
}

/// Write a secret's value to a file only its owner can read, for
/// delivery as a file (section 10.8).
pub fn write_private(path: &Path, value: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
        std::fs::set_permissions(parent, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    }

    replace_file(path, value, 0o400)
}

/// A directory of secrets delivered as files (section 10.8) for something
/// that is being started, which goes when the last holder of this lets go
/// of it, unless it was kept by then. It is made when the directory is
/// named, before anything is written into it, so whatever gives the start
/// up, at whatever step, leaves no file behind (issues 1038 and 1040); the
/// directory it is in goes with it when that leaves it empty.
///
/// A command's run has a directory of its own, which this holds to the
/// run's end; a detached run's outlives the daemon that started it, so
/// `keep` leaves it to the run's record, by which its end removes it. A
/// release's host, a managed server's instances and a service have one
/// that each start writes over, and `keep` leaves it to them once they
/// exist: it is removed with their other directories when they stop.
#[derive(Debug, Clone)]
pub struct SecretFiles(Arc<OwnDirectory>);

/// The directory `SecretFiles` holds, and whether it is left in place.
#[derive(Debug)]
struct OwnDirectory {
    path: PathBuf,
    kept: std::sync::atomic::AtomicBool,
}

impl SecretFiles {
    /// Hold the directory `path`, which need not exist yet.
    pub fn new(path: PathBuf) -> Self {
        Self(Arc::new(OwnDirectory {
            path,
            kept: std::sync::atomic::AtomicBool::new(false),
        }))
    }

    /// The directory.
    pub fn path(&self) -> &Path {
        &self.0.path
    }

    /// Leave the directory in place from now on, for whatever else
    /// removes it: the record of a detached run that has started, or the
    /// host, the instances or the service that was started with it.
    pub fn keep(&self) {
        self.0
            .kept
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

impl Drop for OwnDirectory {
    fn drop(&mut self) {
        if *self.kept.get_mut() {
            return;
        }

        let _ = std::fs::remove_dir_all(&self.path);

        if let Some(within) = self.path.parent() {
            let _ = std::fs::remove_dir(within);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn file_and_exec_stores_resolve_and_say_why_not() {
        let dir = std::env::temp_dir().join(format!("muru-secrets-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("db"), "hunter2\n").unwrap();
        let file = Store {
            name: "local".to_owned(),
            kind: Kind::File(dir.clone()),
        };
        assert_eq!(file.resolve("db").await.unwrap(), "hunter2");
        let missing = file.resolve("other").await.unwrap_err();
        assert!(
            missing.starts_with("secret local/other: not found"),
            "{missing}"
        );
        assert!(file.resolve("../etc").await.is_err());

        let exec = Store {
            name: "cmd".to_owned(),
            kind: Kind::Exec {
                command: vec![
                    "sh".to_owned(),
                    "-c".to_owned(),
                    "echo value-${store:key} $$0 {key}".to_owned(),
                ],
                timeout: Duration::from_secs(5),
            },
        };

        // The key is the one reference the command takes: `$$` is a
        // dollar sign for the shell, and braces are text.

        assert_eq!(exec.resolve("api").await.unwrap(), "value-api sh {key}");
        let failing = Store {
            name: "cmd".to_owned(),
            kind: Kind::Exec {
                command: vec!["sh".to_owned(), "-c".to_owned(), "exit 3".to_owned()],
                timeout: Duration::from_secs(5),
            },
        };
        assert!(failing.resolve("api").await.unwrap_err().contains("failed"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_stores_value_is_replaced_in_one_step_and_a_key_is_checked() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = std::env::temp_dir().join(format!("muru-secret-values-{}", std::process::id()));
        let store = dir.join("store");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("outside"), "kept").unwrap();

        // A value is written with the owner's permissions alone, and a
        // second write replaces it leaving nothing else in the store.

        set_value(&store, "shop.db", "one").unwrap();
        set_value(&store, "shop.db", "two").unwrap();
        assert_eq!(
            std::fs::read_to_string(store.join("shop.db")).unwrap(),
            "two"
        );
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&store.join("shop.db")), 0o600);
        assert_eq!(mode(&store), 0o700);
        assert_eq!(std::fs::read_dir(&store).unwrap().count(), 1);

        // The old value stays until the new one is in place: the file
        // is the same inode until the rename, never absent. A reader
        // that has it open still reads the old value.

        let mut reader = std::fs::File::open(store.join("shop.db")).unwrap();
        set_value(&store, "shop.db", "three").unwrap();
        let mut old = String::new();
        std::io::Read::read_to_string(&mut reader, &mut old).unwrap();
        assert_eq!(old, "two");

        // A key that is not one file of the store is refused by a write
        // and by a removal alike, and nothing outside is touched.

        for key in ["", "../outside", "a/b", ".hidden", ".."] {
            assert!(matches!(
                set_value(&store, key, "x"),
                Err(ValueError::InvalidKey(_))
            ));
            assert!(matches!(
                remove_value(&store, key),
                Err(ValueError::InvalidKey(_))
            ));
        }

        assert_eq!(
            std::fs::read_to_string(dir.join("outside")).unwrap(),
            "kept"
        );

        // Issue 1228: a value is text with the ends of lines after it
        // removed, not empty and no longer than the limit, and what is
        // refused leaves the old value.

        set_value(&store, "shop.db", "four\r\n\n").unwrap();
        assert_eq!(
            std::fs::read_to_string(store.join("shop.db")).unwrap(),
            "four"
        );
        assert!(matches!(
            set_value(&store, "shop.db", "\n"),
            Err(ValueError::EmptyValue)
        ));
        assert!(matches!(
            set_value(&store, "shop.db", &"x".repeat(MAX_VALUE + 1)),
            Err(ValueError::TooLong(_))
        ));
        assert!(matches!(
            set_value(&store, "shop.db", "a\0b"),
            Err(ValueError::NotText)
        ));
        set_value(&store, "blog.db", &"x".repeat(MAX_VALUE)).unwrap();
        assert_eq!(
            std::fs::read_to_string(store.join("shop.db")).unwrap(),
            "four"
        );

        // The listing is the keys with a value, never what is not one,
        // and a store that was never written has none.

        std::fs::create_dir(store.join("folder")).unwrap();
        std::fs::write(store.join(".shop.db.1.2.tmp"), "left").unwrap();
        let keys: Vec<String> = list_values(&store)
            .unwrap()
            .into_iter()
            .map(|(key, set)| {
                assert!(set > 0);
                key
            })
            .collect();
        assert_eq!(keys, ["blog.db", "shop.db"]);
        assert!(list_values(&dir.join("absent")).unwrap().is_empty());
        std::fs::remove_dir(store.join("folder")).unwrap();
        std::fs::remove_file(store.join(".shop.db.1.2.tmp")).unwrap();
        remove_value(&store, "blog.db").unwrap();

        remove_value(&store, "shop.db").unwrap();
        assert!(matches!(
            remove_value(&store, "shop.db"),
            Err(ValueError::NotFound(_))
        ));

        // Issue 1253: a directory its owner made read-only stays so, and
        // a write and a removal say the directory cannot be written, for
        // the store by name. The superuser writes it whatever its mode.

        let superuser = std::os::unix::fs::MetadataExt::uid(&std::fs::metadata(&dir).unwrap()) == 0;

        if !superuser {
            set_value(&store, "shop.db", "five").unwrap();
            std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o500)).unwrap();

            for refused in [
                set_value(&store, "shop.db", "six").unwrap_err(),
                remove_value(&store, "shop.db").unwrap_err(),
            ] {
                assert_eq!(
                    refused.unwritable("local", "the daemon's user").unwrap(),
                    format!(
                        "the directory of the secret store local, {}, cannot be written by \
                         the daemon's user (Permission denied (os error 13)): Muru sets and \
                         removes values only in a directory that user can write",
                        store.display()
                    )
                );
            }

            assert_eq!(mode(&store), 0o500);
            assert_eq!(
                std::fs::read_to_string(store.join("shop.db")).unwrap(),
                "five"
            );
            std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o700)).unwrap();
        }

        // A file delivered to a release is written the same way, for
        // its owner to read only.

        let delivered = dir.join("files").join("TOKEN");
        write_private(&delivered, "a").unwrap();
        write_private(&delivered, "b").unwrap();
        assert_eq!(std::fs::read_to_string(&delivered).unwrap(), "b");
        assert_eq!(mode(&delivered), 0o400);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
