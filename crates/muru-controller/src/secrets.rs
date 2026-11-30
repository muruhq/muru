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

    /// The value for a key, or why there is none; the message never
    /// contains a value.
    pub async fn resolve(&self, key: &str) -> Result<String, String> {
        match &self.kind {
            Kind::File(directory) => {
                if key.is_empty() || key.contains('/') || key.starts_with('.') {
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
                        place: &|_, place| Err(format!("the place {place} has no path here")),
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

/// Write a secret's value to a file only its owner can read, for
/// delivery as a file (section 10.8).
pub fn write_private(path: &Path, value: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
        std::fs::set_permissions(parent, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    }

    let _ = std::fs::remove_file(path);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o400)
        .open(path)?;
    file.write_all(value.as_bytes())?;
    Ok(())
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
}
