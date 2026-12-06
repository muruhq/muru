//! Environment builds (design specification section 8.2): `uv sync
//! --frozen` in the development flavour or the deployment flavour, run
//! for `muructl build`, `muructl run` and the daemon's Building state
//! alike, with the output streamed to whoever asked.

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use crate::interpreter::{Choice, Source, choice};
use crate::uv::{Isolation, Uv, UvError};

/// The lock a build installs from.
pub const LOCK_FILE: &str = "uv.lock";

/// The files a change to which means a new release needs a build, or at
/// least a look: the lock, the manifest and uv's pin.
pub const TRIGGER_FILES: [&str; 3] = [LOCK_FILE, "pyproject.toml", ".python-version"];

/// One build.
#[derive(Debug, Clone)]
pub struct Build {
    /// The project directory.
    pub project: PathBuf,
    /// `--python`, a path or request, when one was given.
    pub python: Option<String>,
    /// The deployment flavour: no dev group, no source builds, bytecode
    /// compiled, the project non-editable outside the source.
    pub deployment: bool,
    /// Dependencies only, before the source is copied in (an image's
    /// dependency layer).
    pub deps_only: bool,
    /// Where the environment goes; the project's `.venv` when none.
    pub target: Option<PathBuf>,
    /// Extras to install, deployment flavour.
    pub extras: Vec<String>,
    /// Dependency groups beyond the defaults, deployment flavour.
    pub groups: Vec<String>,
    /// Whether sdists may be built, deployment flavour.
    pub source_builds: bool,
    /// Whether bytecode is compiled, deployment flavour.
    pub compile_bytecode: bool,
}

/// Why a build failed.
#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    /// uv could not be run.
    #[error(transparent)]
    Uv(#[from] UvError),
    /// uv exited with an error; its output was streamed already.
    #[error("uv sync failed: {last}")]
    Failed {
        /// The last line uv printed.
        last: String,
    },
    /// There is no lock to install from; the message says how to make
    /// one from what the project has.
    #[error("{message}")]
    NoLock {
        /// The project.
        project: PathBuf,
        /// What `missing_lock` says.
        message: String,
    },
    /// The lock can only be empty, since the manifest declares nothing
    /// uv installs.
    #[error("{message}")]
    EmptyLock {
        /// The project.
        project: PathBuf,
        /// What `empty_lock` says.
        message: String,
    },
}

/// What a project's `pyproject.toml` gives uv to lock (issue 1214).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Manifest {
    /// There is none; `requirements` says whether a `requirements.txt`
    /// is there instead.
    Missing {
        /// A `requirements.txt` is in the project.
        requirements: bool,
    },
    /// It has neither a `[project]` table nor a `[tool.uv.workspace]`
    /// one, so a lock made from it installs nothing; `poetry` says
    /// whether it has Poetry's `[tool.poetry]` table.
    Undeclared {
        /// A `[tool.poetry]` table is there.
        poetry: bool,
    },
    /// It declares a project or a workspace, or cannot be read, which
    /// uv reports itself.
    Declared,
}

impl Manifest {
    /// What the project's `pyproject.toml` declares.
    pub fn of(project: &Path) -> Self {
        let Ok(text) = std::fs::read_to_string(project.join("pyproject.toml")) else {
            return Self::Missing {
                requirements: project.join("requirements.txt").is_file(),
            };
        };
        let Ok(table) = text.parse::<toml::Table>() else {
            return Self::Declared;
        };

        let tool = |name: &str| {
            table
                .get("tool")
                .and_then(toml::Value::as_table)
                .and_then(|tool| tool.get(name))
                .and_then(toml::Value::as_table)
        };
        let workspace = tool("uv").is_some_and(|uv| uv.contains_key("workspace"));

        if table.contains_key("project") || workspace {
            return Self::Declared;
        }

        Self::Undeclared {
            poetry: tool("poetry").is_some(),
        }
    }
}

/// What a missing or empty lock is explained for, which says how the
/// message ends: a build, after which the files are committed, or a
/// deploy of a snapshot, which is made again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockFor {
    /// `muructl run`, `muructl build` or the daemon's build.
    Build,
    /// `muructl deploy --snapshot`, whose caller adds how to deploy in
    /// place instead.
    Snapshot,
}

/// Issue 1214: why a project has no lock, and the uv commands that make
/// one from what it has: `uv init --bare` and `uv add` for a project
/// with no `pyproject.toml`, from its `requirements.txt` when it has one;
/// the dependencies declared in `[project]` first for a manifest without
/// that table, such as Poetry's; else `uv lock`.
pub fn missing_lock(project: &Path, purpose: LockFor) -> String {
    let manifest = Manifest::of(project);

    let (cause, steps) = match manifest {
        Manifest::Missing { requirements } => (
            " and no pyproject.toml".to_owned(),
            if requirements {
                "run `uv init --bare`, then `uv add -r requirements.txt`"
            } else {
                "run `uv init --bare`, then `uv add` with the project's dependencies"
            },
        ),
        Manifest::Undeclared { poetry } => (
            format!(", and its pyproject.toml {}", undeclared(poetry)),
            DECLARE,
        ),
        Manifest::Declared => (String::new(), "run `uv lock`"),
    };

    let ending = ending(manifest, purpose);

    match purpose {
        LockFor::Build => format!(
            "{} has no {LOCK_FILE}{cause}; Muru installs from a lock and never resolves, so {steps}{ending}",
            project.display()
        ),
        LockFor::Snapshot => format!(
            "{} has no {LOCK_FILE}{cause}, and a snapshot's environment is built from a lock: {steps}{ending}",
            project.display()
        ),
    }
}

/// Issue 1214: why a lock can only be empty, when the project's
/// `pyproject.toml` declares neither a project nor a workspace, which is
/// a build refused rather than an environment with nothing in it.
pub fn empty_lock(project: &Path, purpose: LockFor) -> Option<String> {
    let manifest = Manifest::of(project);

    let Manifest::Undeclared { poetry } = manifest else {
        return None;
    };

    Some(format!(
        "the {LOCK_FILE} of {} installs nothing, since its pyproject.toml {}: {DECLARE}{}",
        project.display(),
        undeclared(poetry),
        ending(manifest, purpose)
    ))
}

/// What a manifest without a project table should do.
const DECLARE: &str = "declare the dependencies in [project], then run `uv lock`";

/// What a manifest without a project table lacks.
fn undeclared(poetry: bool) -> &'static str {
    if poetry {
        "has no [project] table, whose dependencies are what uv installs, and uv reads nothing \
         of Poetry's [tool.poetry]"
    } else {
        "has no [project] table, whose dependencies are what uv installs"
    }
}

/// How a message ends: the files to commit after a build, or the
/// deploy to make again.
fn ending(manifest: Manifest, purpose: LockFor) -> &'static str {
    match (purpose, manifest) {
        (LockFor::Build, Manifest::Declared) => " and commit the file",
        (LockFor::Build, _) => ", then commit pyproject.toml and uv.lock",
        (LockFor::Snapshot, _) => " there and deploy again",
    }
}

impl Build {
    /// Where the environment goes, a relative target made absolute from
    /// the working directory (issue 1134): uv would take it from its own,
    /// the project, while muructl probes the environment and records the
    /// build where the user named it.
    pub fn target(&self) -> Option<PathBuf> {
        self.target
            .as_ref()
            .map(|target| std::path::absolute(target).unwrap_or_else(|_| target.clone()))
    }

    /// The arguments after `uv`.
    pub fn args(&self) -> Vec<String> {
        let mut args = vec!["sync".to_owned(), "--frozen".to_owned()];
        args.push("--project".to_owned());
        args.push(self.project.display().to_string());

        if let Some(python) = &self.python {
            args.push("--python".to_owned());
            args.push(python.clone());
        }

        if self.deployment {
            args.push("--no-dev".to_owned());

            if !self.source_builds {
                args.push("--no-build".to_owned());
            }

            if self.compile_bytecode {
                args.push("--compile-bytecode".to_owned());
            }

            if self.deps_only {
                args.push("--no-install-project".to_owned());
            }

            if self
                .target()
                .is_some_and(|target| !target.starts_with(&self.project))
            {
                args.push("--no-editable".to_owned());
            }

            for extra in &self.extras {
                args.push("--extra".to_owned());
                args.push(extra.clone());
            }

            for group in &self.groups {
                args.push("--group".to_owned());
                args.push(group.clone());
            }
        }

        args
    }

    /// The command as a user would type it, for the line that announces
    /// it: the project and its path left out, since they are where the
    /// user is.
    pub fn describe(&self) -> String {
        let args = self.args();
        let mut shown = Vec::new();
        let mut skip = false;

        for arg in &args {
            if skip {
                skip = false;
                continue;
            }

            if arg == "--project" {
                skip = true;
                continue;
            }

            shown.push(arg.as_str());
        }

        format!("uv {}", shown.join(" "))
    }

    /// The uv command for the build, for a caller that changes how it runs
    /// (as another user, say) before `run_command`.
    pub fn command(&self, uv: &Uv, isolation: &Isolation) -> std::process::Command {
        let mut command = uv.command(isolation);
        command.args(self.args());

        // uv reads its configuration from the working directory's
        // ancestry, so the build runs inside the project: its own
        // settings apply, never those of wherever muructl was started.

        command.current_dir(&self.project);

        if let Some(target) = self.target() {
            command.env("UV_PROJECT_ENVIRONMENT", target);
        }

        command
    }

    /// Run the build with `uv`, streaming each line of its output to
    /// `on_line` as it arrives.
    pub fn run(
        &self,
        uv: &Uv,
        isolation: &Isolation,
        on_line: &mut dyn FnMut(&str),
    ) -> Result<(), BuildError> {
        self.run_command(self.command(uv, isolation), on_line)
    }

    /// Run a command made by `command`, streaming each line of its output
    /// to `on_line` as it arrives.
    pub fn run_command(
        &self,
        mut command: std::process::Command,
        on_line: &mut dyn FnMut(&str),
    ) -> Result<(), BuildError> {
        if !self.project.join(LOCK_FILE).is_file() {
            return Err(BuildError::NoLock {
                project: self.project.clone(),
                message: missing_lock(&self.project, LockFor::Build),
            });
        }

        // Issue 1214: a lock made from a manifest that declares nothing
        // would build an empty environment, which fails only when the
        // application imports.

        if let Some(message) = empty_lock(&self.project, LockFor::Build) {
            return Err(BuildError::EmptyLock {
                project: self.project.clone(),
                message,
            });
        }

        let uv = PathBuf::from(command.get_program());
        command.stdin(Stdio::null());
        command.stdout(Stdio::piped());
        command.stderr(Stdio::piped());
        let mut child = command.spawn().map_err(|source| UvError::Spawn {
            uv: uv.clone(),
            source,
        })?;

        // uv writes its progress to stderr and little to stdout; both are
        // read on threads of their own and merged in arrival order.

        let (sender, receiver) = std::sync::mpsc::channel::<String>();
        let readers: Vec<_> = [
            child
                .stdout
                .take()
                .map(|out| Box::new(out) as Box<dyn std::io::Read + Send>),
            child
                .stderr
                .take()
                .map(|err| Box::new(err) as Box<dyn std::io::Read + Send>),
        ]
        .into_iter()
        .flatten()
        .map(|stream| {
            let sender = sender.clone();

            std::thread::spawn(move || {
                for line in std::io::BufReader::new(stream).lines() {
                    let Ok(line) = line else {
                        break;
                    };

                    if sender.send(line).is_err() {
                        break;
                    }
                }
            })
        })
        .collect();
        drop(sender);
        let mut last = String::new();

        for line in receiver {
            let line = line.trim_end();

            if line.is_empty() {
                continue;
            }

            on_line(line);
            last = line.to_owned();
        }

        for reader in readers {
            let _ = reader.join();
        }

        let status = child
            .wait()
            .map_err(|source| UvError::Spawn { uv, source })?;

        if !status.success() {
            return Err(BuildError::Failed {
                last: if last.is_empty() {
                    format!("exit status {status}")
                } else {
                    last
                },
            });
        }

        Ok(())
    }
}

/// The lock's SHA-256, shortened, for the record of what was built.
pub fn lock_digest(project: &Path) -> Option<String> {
    let bytes = std::fs::read(project.join(LOCK_FILE)).ok()?;
    let digest = ring::digest::digest(&ring::digest::SHA256, &bytes);
    let hex: String = digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Some(hex[..12].to_owned())
}

/// Whether the source holds compiled bytecode for an interpreter: a
/// `__pycache__` with a file of its cache tag, beside the source. The walk
/// is bounded, since a source tree can be large and the first hit decides.
pub fn precompiled(source: &Path, cache_tag: &str) -> bool {
    let suffix = format!(".{cache_tag}.pyc");
    let mut pending = vec![(source.to_path_buf(), 0usize)];
    let mut seen = 0usize;

    while let Some((dir, depth)) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };

        for entry in entries.flatten() {
            seen += 1;

            if seen > 5000 {
                return false;
            }

            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();

            if path.is_dir() {
                if name == "__pycache__" {
                    let compiled = std::fs::read_dir(&path)
                        .ok()
                        .into_iter()
                        .flatten()
                        .flatten()
                        .any(|file| file.file_name().to_string_lossy().ends_with(&suffix));

                    if compiled {
                        return true;
                    }
                } else if depth < 6
                    && !name.starts_with('.')
                    && name != "node_modules"
                    && name != "site-packages"
                {
                    pending.push((path, depth + 1));
                }
            }
        }
    }

    false
}

/// Issue 1218: `--python` for a build `uv sync` makes in development
/// (`muructl run`, `muructl build` and the rebuild on a change) of
/// `project` into `environment`, from `interpreter::choice`, which every
/// build takes: a path as it is, and a request with `for_uv` applied
/// when uv finds a build with the GIL for it here. Otherwise a request
/// is given as written, which uv may download, since its downloads take
/// no `+gil` and a bare version downloads the build with the GIL;
/// `.python-version` and `requires-python`, which uv reads itself, are
/// then not given. The daemon finds or installs the request itself and
/// gives uv the path (section 8.1).
pub fn sync_python(
    flag: Option<&str>,
    table: Option<&str>,
    project: &Path,
    environment: &Path,
    uv: Option<&Uv>,
) -> Option<String> {
    let request = match choice(flag, table, project, Some(environment))? {
        Choice::Path(path, _) => return Some(path.display().to_string()),
        Choice::Request(request) => request,
    };

    let gil = request.for_uv();

    let found = gil != request.text
        && uv.is_some_and(|uv| {
            uv.python_find(&request.text, &Isolation::default())
                .is_ok_and(|found| found.is_some())
        });

    if found {
        return Some(gil);
    }

    matches!(request.source, Source::Flag | Source::Table).then_some(request.text)
}

/// The project's lock, if it has one.
pub fn lock_file(project: &Path) -> Option<PathBuf> {
    let path = project.join(LOCK_FILE);
    path.is_file().then_some(path)
}

/// Whether the manifest was written after the lock, which is how the two
/// drift: a `pyproject.toml` edited by hand without `uv lock`.
pub fn lock_behind_manifest(project: &Path) -> bool {
    let modified = |name: &str| {
        std::fs::metadata(project.join(name))
            .and_then(|metadata| metadata.modified())
            .ok()
    };

    match (modified(LOCK_FILE), modified("pyproject.toml")) {
        (Some(lock), Some(manifest)) => manifest > lock,
        _ => false,
    }
}

/// The environment a run would use without building, if one exists: the
/// active virtualenv in development, else the project's `.venv`.
pub fn environment(project: &Path, development: bool) -> Option<PathBuf> {
    if development
        && let Some(venv) = std::env::var_os("VIRTUAL_ENV").filter(|value| !value.is_empty())
    {
        let python = PathBuf::from(venv).join("bin").join("python");

        if python.is_file() {
            return Some(python);
        }
    }

    let python = project.join(".venv").join("bin").join("python");
    python.is_file().then_some(python)
}

/// What `uv sync --frozen --dry-run` would change in the project's
/// environment, as one line, or None when it is up to date with the lock.
pub fn behind_lock(
    project: &Path,
    python: Option<&str>,
    uv: &Uv,
    isolation: &Isolation,
) -> Result<Option<String>, UvError> {
    let mut command = uv.command(isolation);
    command.args(["sync", "--frozen", "--dry-run", "--project"]);
    command.arg(project);
    command.current_dir(project);

    if let Some(python) = python {
        command.arg("--python").arg(python);
    }

    let output = command.output().map_err(|source| UvError::Spawn {
        uv: uv.path.clone(),
        source,
    })?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    if !output.status.success() {
        return Err(UvError::Failed {
            command: "uv sync --frozen --dry-run".to_owned(),
            message: text
                .lines()
                .map(str::trim)
                .rfind(|line| !line.is_empty())
                .unwrap_or("no output")
                .to_owned(),
        });
    }

    if text.contains("Would make no changes") {
        return Ok(None);
    }

    // The summary lines: "Would install 3 packages", "Would uninstall 1
    // package", each a change the environment is behind by.

    let changes: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| {
            line.starts_with("Would ")
                && !line.starts_with("Would use")
                && !line.starts_with("Would create")
        })
        .collect();

    Ok(Some(if changes.is_empty() {
        "the environment differs from the lock".to_owned()
    } else {
        changes.join(", ").to_lowercase()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uv_sync_is_given_the_build_with_the_gil_when_uv_finds_one() {
        // Issue 1218, from the cases of issue 1113: a uv that has a build
        // with the GIL of 3.15 alone.

        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        let environment = project.join(".venv");
        std::fs::create_dir(&project).unwrap();
        let fake = crate::uv::tests::fake_uv_for(dir.path(), "3.15+gil", "/opt/python3.15");
        let uv = Uv::find(Some(&fake)).unwrap();
        let uv = Some(&uv);

        let python = |flag: Option<&str>, table: Option<&str>, uv: Option<&Uv>| {
            sync_python(flag, table, &project, &environment, uv)
        };

        // Nothing given, no pin and no requires-python: nothing.

        assert_eq!(python(None, None, uv), None);

        // requires-python, for an environment to be made, with the
        // build with the GIL asked for when there is one here (as
        // `>=3.12+gil` is not, to this uv), else left to uv.

        std::fs::write(
            project.join("pyproject.toml"),
            "[project]\nname = \"shop\"\nrequires-python = \">=3.15\"\n",
        )
        .unwrap();
        assert_eq!(python(None, None, uv), None);

        let fake = crate::uv::tests::fake_uv_for(dir.path(), ">=3.15+gil", "/opt/python3.15");
        let ranged = Uv::find(Some(&fake)).unwrap();
        assert_eq!(
            python(None, None, Some(&ranged)).as_deref(),
            Some(">=3.15+gil")
        );

        // A pin that names no build, with the build with the GIL here.

        let fake = crate::uv::tests::fake_uv_for(dir.path(), "3.15+gil", "/opt/python3.15");
        let uv = Uv::find(Some(&fake)).unwrap();
        let uv = Some(&uv);
        std::fs::write(project.join(".python-version"), "3.15\n").unwrap();
        assert_eq!(python(None, None, uv).as_deref(), Some("3.15+gil"));

        // Without one here, a pin is left to uv and a request given as
        // it is, which uv may download.

        std::fs::write(project.join(".python-version"), "3.14\n").unwrap();
        assert_eq!(python(None, None, uv), None);
        assert_eq!(python(None, Some("3.14"), uv).as_deref(), Some("3.14"));
        assert_eq!(python(Some("3.15"), None, None).as_deref(), Some("3.15"));

        // What is given wins, a build named as it is and a path made the
        // project's.

        assert_eq!(
            python(Some("3.15"), Some("3.14"), uv).as_deref(),
            Some("3.15+gil")
        );
        assert_eq!(python(Some("3.15t"), None, uv).as_deref(), Some("3.15t"));
        assert_eq!(
            python(Some("3.15+freethreaded"), None, uv).as_deref(),
            Some("3.15+freethreaded")
        );
        assert_eq!(
            python(Some("env/bin/python"), None, uv),
            Some(project.join("env/bin/python").display().to_string())
        );
    }

    #[test]
    fn the_two_flavours_spell_their_uv_commands() {
        let development = Build {
            project: PathBuf::from("/srv/shop"),
            python: Some("3.13".to_owned()),
            deployment: false,
            deps_only: false,
            target: None,
            extras: vec!["postgres".to_owned()],
            groups: Vec::new(),
            source_builds: false,
            compile_bytecode: true,
        };

        assert_eq!(
            development.describe(),
            "uv sync --frozen --python 3.13",
            "the development flavour is what the developer would type"
        );

        let deployment = Build {
            deployment: true,
            deps_only: true,
            target: Some(PathBuf::from("/var/lib/muru/envs/shop/r42")),
            python: None,
            ..development.clone()
        };
        assert_eq!(
            deployment.describe(),
            "uv sync --frozen --no-dev --no-build --compile-bytecode --no-install-project --no-editable --extra postgres"
        );

        let inside = Build {
            target: Some(PathBuf::from("/srv/shop/.venv")),
            source_builds: true,
            deps_only: false,
            ..deployment
        };
        assert_eq!(
            inside.describe(),
            "uv sync --frozen --no-dev --compile-bytecode --extra postgres",
            "an environment inside the source keeps the project editable"
        );
    }

    #[test]
    fn a_relative_target_is_given_to_uv_from_the_working_directory() {
        // Issue 1134: uv runs in the project, so a relative target would
        // land there, apart from where muructl looks for it.

        let dir = tempfile::tempdir().unwrap();
        let uv = Uv::find(Some(&crate::uv::tests::fake_uv(dir.path(), None))).unwrap();
        let cwd = std::env::current_dir().unwrap();

        let build = Build {
            project: PathBuf::from("/srv/shop"),
            python: None,
            deployment: true,
            deps_only: false,
            target: Some(PathBuf::from("env")),
            extras: Vec::new(),
            groups: Vec::new(),
            source_builds: false,
            compile_bytecode: true,
        };

        let command = build.command(&uv, &crate::uv::Isolation::default());
        let given = command
            .get_envs()
            .find(|(name, _)| *name == "UV_PROJECT_ENVIRONMENT")
            .and_then(|(_, value)| value);
        assert_eq!(given, Some(cwd.join("env").as_os_str()));
        assert_eq!(build.target(), Some(cwd.join("env")));

        // Inside the project, the project stays editable.

        let inside = Build {
            project: cwd.clone(),
            target: Some(PathBuf::from("env")),
            ..build
        };
        assert!(!inside.args().contains(&"--no-editable".to_owned()));
    }

    #[test]
    fn a_project_without_a_lock_cannot_be_built() {
        let dir = tempfile::tempdir().unwrap();
        let fake = crate::uv::tests::fake_uv(dir.path(), None);
        let uv = Uv::find(Some(&fake)).unwrap();
        let build = Build {
            project: dir.path().to_path_buf(),
            python: None,
            deployment: false,
            deps_only: false,
            target: None,
            extras: Vec::new(),
            groups: Vec::new(),
            source_builds: false,
            compile_bytecode: false,
        };
        std::fs::write(dir.path().join("pyproject.toml"), "[project]\nname = 'x'\n").unwrap();
        let error = build
            .run(&uv, &Isolation::default(), &mut |_| {})
            .unwrap_err();

        assert!(matches!(error, BuildError::NoLock { .. }));
        assert!(
            error
                .to_string()
                .contains("so run `uv lock` and commit the file")
        );
        assert_eq!(lock_file(dir.path()), None);
        assert!(!lock_behind_manifest(dir.path()));

        // Issue 1214: a lock from a manifest that declares nothing is
        // refused, since it would build an empty environment.

        std::fs::write(dir.path().join(LOCK_FILE), "version = 1\n").unwrap();
        std::fs::write(
            dir.path().join("pyproject.toml"),
            "[tool.poetry]\nname = 'x'\n",
        )
        .unwrap();
        let error = build
            .run(&uv, &Isolation::default(), &mut |_| {})
            .unwrap_err();

        assert!(matches!(error, BuildError::EmptyLock { .. }));
        assert_eq!(
            error.to_string(),
            format!(
                "the uv.lock of {} installs nothing, since its pyproject.toml has no [project] \
                 table, whose dependencies are what uv installs, and uv reads nothing of Poetry's \
                 [tool.poetry]: declare the dependencies in [project], then run `uv lock`, then \
                 commit pyproject.toml and uv.lock",
                dir.path().display()
            )
        );
    }

    #[test]
    fn a_missing_lock_is_explained_by_what_the_project_has() {
        // Issue 1214: the commands named are ones that work for the
        // project in front of the user.

        let dir = tempfile::tempdir().unwrap();
        let project = dir.path();
        let shown = project.display();
        let manifest = project.join("pyproject.toml");
        let said = |purpose: LockFor| missing_lock(project, purpose);

        // No pyproject.toml: uv init --bare makes one, and uv add fills
        // it, from requirements.txt when there is one.

        assert_eq!(
            Manifest::of(project),
            Manifest::Missing {
                requirements: false
            }
        );
        assert_eq!(
            said(LockFor::Build),
            format!(
                "{shown} has no uv.lock and no pyproject.toml; Muru installs from a lock and never \
                 resolves, so run `uv init --bare`, then `uv add` with the project's dependencies, \
                 then commit pyproject.toml and uv.lock"
            )
        );

        std::fs::write(project.join("requirements.txt"), "flask\n").unwrap();
        assert_eq!(
            said(LockFor::Build),
            format!(
                "{shown} has no uv.lock and no pyproject.toml; Muru installs from a lock and never \
                 resolves, so run `uv init --bare`, then `uv add -r requirements.txt`, then commit \
                 pyproject.toml and uv.lock"
            )
        );
        assert_eq!(
            said(LockFor::Snapshot),
            format!(
                "{shown} has no uv.lock and no pyproject.toml, and a snapshot's environment is \
                 built from a lock: run `uv init --bare`, then `uv add -r requirements.txt` there \
                 and deploy again"
            )
        );

        // A manifest with no [project] table: the dependencies are
        // declared there first, with Poetry named when it is Poetry's.

        std::fs::write(&manifest, "[tool.poetry]\nname = 'x'\n").unwrap();
        assert_eq!(Manifest::of(project), Manifest::Undeclared { poetry: true });
        assert_eq!(
            said(LockFor::Build),
            format!(
                "{shown} has no uv.lock, and its pyproject.toml has no [project] table, whose \
                 dependencies are what uv installs, and uv reads nothing of Poetry's \
                 [tool.poetry]; Muru installs from a lock and never resolves, so declare the \
                 dependencies in [project], then run `uv lock`, then commit pyproject.toml and \
                 uv.lock"
            )
        );

        std::fs::write(&manifest, "[tool.black]\nline-length = 99\n").unwrap();
        assert_eq!(
            said(LockFor::Snapshot),
            format!(
                "{shown} has no uv.lock, and its pyproject.toml has no [project] table, whose \
                 dependencies are what uv installs, and a snapshot's environment is built from a \
                 lock: declare the dependencies in [project], then run `uv lock` there and deploy \
                 again"
            )
        );
        assert!(empty_lock(project, LockFor::Build).is_some());

        // A project or a workspace: uv lock, and no lock of theirs is
        // empty.

        for declared in [
            "[project]\nname = 'x'\n",
            "[tool.uv.workspace]\nmembers = ['packages/*']\n",
            "not toml [",
        ] {
            std::fs::write(&manifest, declared).unwrap();
            assert_eq!(Manifest::of(project), Manifest::Declared, "{declared}");
            assert_eq!(empty_lock(project, LockFor::Build), None, "{declared}");
        }

        assert_eq!(
            said(LockFor::Build),
            format!(
                "{shown} has no uv.lock; Muru installs from a lock and never resolves, so run \
                 `uv lock` and commit the file"
            )
        );
        assert_eq!(
            said(LockFor::Snapshot),
            format!(
                "{shown} has no uv.lock, and a snapshot's environment is built from a lock: run \
                 `uv lock` there and deploy again"
            )
        );
    }

    #[test]
    fn a_manifest_newer_than_the_lock_is_noticed() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(LOCK_FILE), "version = 1\n").unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        std::fs::File::open(dir.path().join(LOCK_FILE))
            .unwrap()
            .set_modified(old)
            .unwrap();
        std::fs::write(dir.path().join("pyproject.toml"), "[project]\nname = 'x'\n").unwrap();

        assert!(lock_behind_manifest(dir.path()));
        assert!(lock_file(dir.path()).is_some());
        assert_eq!(lock_digest(dir.path()).unwrap().len(), 12);
    }
}
