//! Provisioning as `muructl run`, `muructl build` and `muructl runtime`
//! see it (design specification section 8): the developer's own uv and
//! directories, the user cache for the runtime library, and the
//! environment variables that stand in for the daemon's `[tools]` table.

use std::path::{Path, PathBuf};

use anyhow::Context;
use clap::Subcommand;

/// The setting that names a wheel directory in development.
pub const WHEEL_DIR_VARIABLE: &str = muru_provision::runtime::WHEEL_DIR_VARIABLE;

/// muructl's version as PyPI spells it.
pub fn version() -> String {
    muru_provision::runtime::pep440(env!("CARGO_PKG_VERSION"))
}

/// Whether the network is off limits: `MURU_OFFLINE`, or uv's own
/// `UV_OFFLINE`, set to anything but an empty string, 0 or false.
pub fn offline() -> bool {
    ["MURU_OFFLINE", "UV_OFFLINE"].iter().any(|name| {
        std::env::var(name)
            .ok()
            .is_some_and(|value| !matches!(value.trim(), "" | "0" | "false" | "no"))
    })
}

/// The wheel directory named by `MURU_WHEEL_DIR`, if any.
pub fn wheel_dir() -> Option<PathBuf> {
    muru_provision::runtime::wheel_dir_from_environment()
}

/// Provide the runtime library for a probed interpreter in development:
/// the environment's own `muru` when it matches, else the user cache,
/// else a fetch (section 8.3).
pub async fn runtime(probe: &muru_provision::Probe) -> anyhow::Result<muru_provision::Provided> {
    let root = crate::devcert::cache_dir()?.join("runtime");
    let version = version();
    let wheel_dir = wheel_dir();
    let options = muru_provision::runtime::Options {
        probe,
        version: &version,
        root: &root,
        wheel_dir: wheel_dir.as_deref(),
        offline: offline(),
    };

    Ok(muru_provision::runtime::provide(&options, WHEEL_DIR_VARIABLE).await?)
}

/// `muructl runtime`: the runtime library on its own.
#[derive(Debug, Subcommand)]
pub enum RuntimeCommand {
    /// Unpack the runtime library for an interpreter into a directory to
    /// put on PYTHONPATH, which is how an image gets it.
    Install {
        /// The interpreter the library is for.
        #[arg(long, value_name = "PYTHON")]
        python: PathBuf,

        /// The directory to unpack into; it then holds the muru package.
        #[arg(long, value_name = "DIR")]
        target: PathBuf,

        /// A directory of wheels to look in before PyPI (default:
        /// MURU_WHEEL_DIR).
        #[arg(long, value_name = "DIR")]
        wheel_dir: Option<PathBuf>,

        /// Never use the network (default: MURU_OFFLINE or UV_OFFLINE).
        #[arg(long)]
        offline: bool,
    },
}

/// Run a `muructl runtime` command.
pub async fn run(command: RuntimeCommand) -> anyhow::Result<()> {
    match command {
        RuntimeCommand::Install {
            python,
            target,
            wheel_dir,
            offline: flag,
        } => {
            let probe = muru_provision::probe::probe(&python)
                .with_context(|| format!("probing {}", python.display()))?;

            if let Some(reason) = probe.unsupported() {
                anyhow::bail!("{}: {reason}", python.display());
            }

            let version = version();
            let wheel_dir = wheel_dir.or_else(self::wheel_dir);
            let options = muru_provision::runtime::Options {
                probe: &probe,
                version: &version,
                root: Path::new("."),
                wheel_dir: wheel_dir.as_deref(),
                offline: flag || offline(),
            };
            let installed = muru_provision::runtime::install(&options, &target).await?;
            println!(
                "muru: {} into {} for {}; put the directory first on PYTHONPATH",
                installed.describe(),
                target.display(),
                probe.describe()
            );
            Ok(())
        }
    }
}

/// The build mode in force for a run: the flag, else `muru.local.toml`,
/// else the project's `[tool.muru.build]`, else auto in development mode
/// and never under --allow-public, where nothing is built unasked.
pub fn effective_when(
    flag: Option<&str>,
    local: Option<muru_config::BuildWhen>,
    table: Option<&muru_config::Build>,
    development: bool,
) -> anyhow::Result<muru_config::BuildWhen> {
    if let Some(text) = flag {
        return text
            .parse()
            .map_err(|error: String| anyhow::anyhow!("--build {error}"));
    }

    Ok(local
        .or_else(|| table.and_then(|table| table.when))
        .unwrap_or(if development {
            muru_config::BuildWhen::Auto
        } else {
            muru_config::BuildWhen::Never
        }))
}

/// The interpreter `uv sync` builds the environment for, as its `--python`
/// takes it: the `--python` or `python` value, a path made the project's,
/// else the project's `.python-version`. A request that names no build is
/// given with `+gil` when `uv` finds a build with the GIL here (issue
/// 1113), as when the interpreter is resolved; otherwise as written,
/// which uv may download, since its downloads take no `+gil` and a bare
/// version downloads the build with the GIL. `.python-version` is given
/// only then, since uv reads it itself, and `requires-python`, a range
/// rather than a request, never is, so an environment that meets it is
/// kept whatever it was built on.
fn python_for_uv(
    flag: Option<&str>,
    table: Option<&str>,
    project: &Path,
    uv: Option<&muru_provision::Uv>,
) -> Option<String> {
    let given = flag.or(table);

    let request = match given.map(|text| muru_provision::Python::parse(text, project)) {
        Some(muru_provision::Python::Path(path)) => return Some(path.display().to_string()),
        Some(muru_provision::Python::Request(request)) => request,
        None => muru_provision::interpreter::version_file(project)?,
    };

    let gil = muru_provision::interpreter::for_uv(&request);

    let found = gil != request
        && uv.is_some_and(|uv| {
            uv.python_find(&request, &muru_provision::Isolation::default())
                .is_ok_and(|found| found.is_some())
        });

    if found {
        Some(gil)
    } else {
        given.map(|_| request)
    }
}

/// Section 8.2: the build `muructl run` does before it serves, under the
/// build mode. Returns whether an environment was built.
pub async fn prepare(
    project: &Path,
    when: muru_config::BuildWhen,
    flag: Option<&str>,
    table: Option<&str>,
    development: bool,
) -> anyhow::Result<bool> {
    use muru_config::BuildWhen;

    let lock = muru_provision::build::lock_file(project);
    let environment = muru_provision::build::environment(project, development);
    let python = python_for_uv(
        flag,
        table,
        project,
        muru_provision::Uv::find(None).as_ref(),
    );

    if lock.is_some() && muru_provision::build::lock_behind_manifest(project) {
        println!(
            "muru: pyproject.toml is newer than uv.lock; run uv lock if the dependencies changed"
        );
    }

    match (when, &lock, &environment) {
        (_, None, _) => Ok(false),
        (BuildWhen::Never, Some(_), None) => {
            println!(
                "muru: no environment for this project and the build mode is never; muructl build \
                 makes one from uv.lock"
            );
            Ok(false)
        }
        (BuildWhen::Never, Some(_), Some(_)) => Ok(false),
        (BuildWhen::Auto, Some(_), None) | (BuildWhen::Always, Some(_), _) => {
            let reason = if environment.is_some() {
                "the build mode is always"
            } else {
                "no environment for this project"
            };

            build_environment(project, python.as_deref(), development, reason).await
        }
        (BuildWhen::Auto, Some(_), Some(_)) => {
            // Used as it is, however stale, but said when it is behind.

            let Some(uv) = muru_provision::Uv::find(None) else {
                return Ok(false);
            };
            let project = project.to_path_buf();
            let behind = tokio::task::spawn_blocking(move || {
                muru_provision::build::behind_lock(
                    &project,
                    python.as_deref(),
                    &uv,
                    &muru_provision::Isolation::default(),
                )
            })
            .await?;

            match behind {
                Ok(Some(changes)) => println!(
                    "muru: the environment is behind uv.lock ({changes}); run with --build, or \
                     muructl build, to bring it up to date"
                ),
                Ok(None) => {}
                Err(error) => {
                    println!("muru: could not compare the environment with uv.lock: {error}")
                }
            }

            Ok(false)
        }
    }
}

/// Section 8.2 under reload: a change to the lock or to what names the
/// interpreter builds before the new release; a manifest change alone
/// does not. `requires` is the requires-python last seen, updated here.
/// Returns whether an environment was built.
pub async fn rebuild(
    project: &Path,
    when: muru_config::BuildWhen,
    flag: Option<&str>,
    table: Option<&str>,
    development: bool,
    changed: &[PathBuf],
    requires: &mut Option<String>,
) -> anyhow::Result<bool> {
    let names: Vec<&str> = changed
        .iter()
        .filter_map(|path| path.file_name().and_then(|name| name.to_str()))
        .collect();
    let lock_changed = names.contains(&muru_provision::build::LOCK_FILE);
    let pin_changed = names.contains(&".python-version");
    let manifest_changed = names.contains(&"pyproject.toml");
    let now = muru_provision::interpreter::requires_python(project).map(|set| set.to_string());
    let requirement_changed = manifest_changed && now != *requires;
    *requires = now;

    if when == muru_config::BuildWhen::Never || muru_provision::build::lock_file(project).is_none()
    {
        return Ok(false);
    }

    if lock_changed || pin_changed || requirement_changed {
        let reason = if lock_changed {
            "uv.lock changed"
        } else if pin_changed {
            ".python-version changed"
        } else {
            "requires-python changed"
        };
        let python = python_for_uv(
            flag,
            table,
            project,
            muru_provision::Uv::find(None).as_ref(),
        );
        return build_environment(project, python.as_deref(), development, reason).await;
    }

    if manifest_changed && muru_provision::build::lock_behind_manifest(project) {
        println!(
            "muru: pyproject.toml changed and is newer than uv.lock; run uv lock if the \
             dependencies changed"
        );
    }

    Ok(false)
}

/// Build the project's environment in the development flavour, with
/// the developer's own uv, streaming uv's lines to the terminal. Without
/// uv nothing is built and the message says what to install.
async fn build_environment(
    project: &Path,
    python: Option<&str>,
    development: bool,
    reason: &str,
) -> anyhow::Result<bool> {
    let Some(uv) = muru_provision::Uv::find(None) else {
        println!(
            "muru: {reason}, but uv was not found on PATH, beside muructl or in MURU_UV, so the \
             environment was not built; install uv, or make the environment yourself"
        );
        return Ok(false);
    };
    let build = muru_provision::Build {
        project: project.to_path_buf(),
        python: python.map(str::to_owned),
        deployment: false,
        deps_only: false,
        target: None,
        extras: Vec::new(),
        groups: Vec::new(),
        source_builds: false,
        compile_bytecode: false,
    };
    build_line(&format!(
        "{reason}, building .venv with {}",
        build.describe()
    ));
    let isolation = muru_provision::Isolation::default();
    let _ = development;

    tokio::task::spawn_blocking(move || build.run(&uv, &isolation, &mut build_line))
        .await?
        .map_err(|error| anyhow::anyhow!("the environment build failed: {error}"))?;

    // Issue 1105: the run's build is a development one, and says so in
    // place of any record a deployment build left in the environment.

    let environment = project.join(".venv");
    let record = muru_provision::Record::new(
        muru_provision::record::Kind::Development,
        &version(),
        project,
        None,
    );

    if environment.is_dir()
        && let Err(error) = record.write(&environment)
    {
        build_line(&format!(
            "could not record the build in {}: {error}",
            muru_provision::record::path(&environment).display()
        ));
    }

    Ok(true)
}

/// `muructl build`: the provisioning procedure as a command.
#[derive(Debug, clap::Args)]
pub struct BuildArgs {
    /// The project directory (default: the current directory).
    #[arg(value_name = "PATH")]
    project: Option<PathBuf>,

    /// Build what the daemon or an image runs: no dev group, no source
    /// builds, bytecode compiled, the project's extras and groups.
    #[arg(long)]
    deployment: bool,

    /// Dependencies only, before the source is copied in.
    #[arg(long, requires = "deployment")]
    deps_only: bool,

    /// Where the environment goes, a relative path taken from the working
    /// directory (default: the project's .venv).
    #[arg(long, value_name = "DIR")]
    target: Option<PathBuf>,

    /// Where the runtime library goes, a relative path taken from the
    /// working directory (default: the user cache).
    #[arg(long, value_name = "DIR")]
    runtime_dir: Option<PathBuf>,

    /// The interpreter: a path (a relative one with a directory in it is
    /// the project's), or a version request such as 3.13.
    #[arg(long, value_name = "PATH or VERSION")]
    python: Option<String>,

    /// An extra to install, deployment flavour; repeatable.
    #[arg(long, value_name = "NAME")]
    extra: Vec<String>,

    /// A dependency group to install, deployment flavour; repeatable.
    #[arg(long, value_name = "NAME")]
    group: Vec<String>,

    /// Skip the runtime library, for an image that brings its own.
    #[arg(long)]
    no_runtime: bool,
}

/// Run `muructl build`.
pub async fn build(args: BuildArgs) -> anyhow::Result<()> {
    let project = args
        .project
        .unwrap_or_else(|| PathBuf::from("."))
        .canonicalize()
        .context("the project directory does not exist")?;
    let table = muru_config::load_project(&project)?
        .map(|(_, table)| table)
        .unwrap_or_default();
    let settings = table.build.clone().unwrap_or_default();

    if muru_provision::build::lock_file(&project).is_none() {
        anyhow::bail!(
            "{} has no uv.lock; Muru installs from a lock and never resolves, so run uv lock and \
             commit the file",
            project.display()
        );
    }

    let Some(uv) = muru_provision::Uv::find(None) else {
        anyhow::bail!(
            "uv was not found on PATH, beside muructl or in MURU_UV, and building needs it; \
             install uv, or set MURU_UV to where it is"
        );
    };
    let python = python_for_uv(
        args.python.as_deref(),
        table.python.as_deref(),
        &project,
        Some(&uv),
    );
    let mut extras = settings.extras.clone();
    extras.extend(args.extra.iter().cloned());
    let mut groups = settings.groups.clone();
    groups.extend(args.group.iter().cloned());
    let build = muru_provision::Build {
        project: project.clone(),
        python,
        deployment: args.deployment,
        deps_only: args.deps_only,
        target: args.target.clone(),
        extras,
        groups,
        source_builds: settings.source_builds.unwrap_or(false),
        compile_bytecode: settings.compile_bytecode.unwrap_or(true),
    };
    let environment = args.target.clone().unwrap_or_else(|| project.join(".venv"));
    build_line(&format!(
        "building {} with {}",
        environment.display(),
        build.describe()
    ));
    let isolation = muru_provision::Isolation::default();

    tokio::task::spawn_blocking(move || build.run(&uv, &isolation, &mut build_line))
        .await?
        .map_err(|error| anyhow::anyhow!("the environment build failed: {error}"))?;

    // What was built, probed, and the runtime library for it.

    let interpreter = environment.join("bin").join("python");
    let probe = muru_provision::probe::probe(&interpreter)
        .with_context(|| format!("probing {}", interpreter.display()))?;

    if let Some(reason) = probe.unsupported() {
        anyhow::bail!("{}: {reason}", interpreter.display());
    }

    println!(
        "muru: built {} on {}",
        environment.display(),
        probe.describe()
    );

    let runtime_dir = args.runtime_dir.as_deref().filter(|_| !args.no_runtime);

    match runtime_dir {
        _ if args.no_runtime => {}
        Some(dir) => {
            let version = version();
            let wheel_dir = wheel_dir();
            let options = muru_provision::runtime::Options {
                probe: &probe,
                version: &version,
                root: Path::new("."),
                wheel_dir: wheel_dir.as_deref(),
                offline: offline(),
            };
            let installed = muru_provision::runtime::install(&options, dir).await?;
            println!("muru: {} into {}", installed.describe(), dir.display());
        }
        None => {
            let library = runtime(&probe).await?;

            for note in &library.notes {
                println!("muru: {note}");
            }

            println!("muru: {}", library.describe());
        }
    }

    // Issue 1105: the record of the build, written last, so only an
    // environment built to the end has one; a build of the dependencies
    // alone writes none.

    if !args.deps_only {
        let kind = if args.deployment {
            muru_provision::record::Kind::Deployment
        } else {
            muru_provision::record::Kind::Development
        };

        record(&environment, kind, &project, runtime_dir)?;
    }

    Ok(())
}

/// Write the record of a build of `project` into `environment`, saying
/// where it went.
fn record(
    environment: &Path,
    kind: muru_provision::record::Kind,
    project: &Path,
    runtime_dir: Option<&Path>,
) -> anyhow::Result<()> {
    let record = muru_provision::Record::new(kind, &version(), project, runtime_dir);

    record.write(environment).with_context(|| {
        format!(
            "writing {}",
            muru_provision::record::path(environment).display()
        )
    })?;

    println!(
        "muru: recorded the build in {}",
        muru_provision::record::path(environment).display()
    );
    Ok(())
}

/// Write a line of a build, or what the build is, as one of Muru's own
/// lines: with the time where the output wants one, and in JSON as a
/// record of kind `build`.
fn build_line(line: &str) {
    muru_common::log::line_of_kind(
        muru_common::log::Stream::Stdout,
        "build",
        "muru",
        format_args!("{line}"),
    );
}

#[cfg(test)]
mod tests {
    use super::python_for_uv;

    #[test]
    fn uv_sync_is_given_the_build_with_the_gil_when_uv_finds_one() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir(&project).unwrap();

        // A uv that has a build with the GIL of 3.15 alone, written by a
        // shell rather than by this process (issue 1139): a test on
        // another thread that forks while this process holds the file
        // open for writing keeps it open in its child until that child
        // execs, and running the script then fails with ETXTBSY.

        let fake = dir.path().join("uv");
        let script = "#!/bin/sh\ncase \"$*\" in\n*'python find 3.15+gil'*) echo /opt/python3.15;;\n\
             *'python find'*) echo 'error: No interpreter found' >&2; exit 2;;\nesac\n";

        let written = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                "printf '%s' \"$2\" > \"$1\" && /bin/chmod 755 \"$1\"",
                "sh",
            ])
            .arg(&fake)
            .arg(script)
            .status()
            .unwrap();

        assert!(
            written.success(),
            "writing the fake uv at {}",
            fake.display()
        );
        let uv = muru_provision::Uv::find(Some(&fake)).unwrap();
        let uv = Some(&uv);

        // Issue 1113: nothing given and no pin, nothing; requires-python
        // is never given, so an environment that meets it is kept.

        std::fs::write(
            project.join("pyproject.toml"),
            "[project]\nname = \"shop\"\nrequires-python = \">=3.12\"\n",
        )
        .unwrap();
        assert_eq!(python_for_uv(None, None, &project, uv), None);

        // A pin that names no build, with the build with the GIL here.

        std::fs::write(project.join(".python-version"), "3.15\n").unwrap();
        assert_eq!(
            python_for_uv(None, None, &project, uv).as_deref(),
            Some("3.15+gil")
        );

        // Without one here, a pin is left to uv and a request given as
        // it is, which uv may download.

        std::fs::write(project.join(".python-version"), "3.14\n").unwrap();
        assert_eq!(python_for_uv(None, None, &project, uv), None);
        assert_eq!(
            python_for_uv(None, Some("3.14"), &project, uv).as_deref(),
            Some("3.14")
        );
        assert_eq!(
            python_for_uv(Some("3.15"), None, &project, None).as_deref(),
            Some("3.15")
        );

        // What is given wins, a build named as it is and a path made the
        // project's.

        assert_eq!(
            python_for_uv(Some("3.15"), Some("3.14"), &project, uv).as_deref(),
            Some("3.15+gil")
        );
        assert_eq!(
            python_for_uv(Some("3.15t"), None, &project, uv).as_deref(),
            Some("3.15t")
        );
        assert_eq!(
            python_for_uv(Some("env/bin/python"), None, &project, uv),
            Some(project.join("env/bin/python").display().to_string())
        );
    }
}
