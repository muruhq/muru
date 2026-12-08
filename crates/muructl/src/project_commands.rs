//! Commands for the project here (design specification section 9.12):
//! what a development run, `muructl serve` and muructl on its own run a
//! declared or a one-off command with. Each takes the project's commands
//! from its file, the interpreter and runtime library the application is
//! served with, and the environment its workers have.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use clap::Args;
use muru_controller::commands::{CommandRequest, Interpreter, Prepared, Record};
use muru_controller::logs::Logs;
use muru_controller::model::CommandSpec;

/// What a command of the project runs with.
#[derive(Debug, Clone)]
pub struct Context {
    /// The application, as a run's log names it.
    pub app: String,
    /// The release that serves, as the log names it; empty for a command
    /// run on its own, where there is none.
    pub release: String,
    /// The project directory, which the command runs in.
    pub project: PathBuf,
    /// The interpreter.
    pub python: PathBuf,
    /// The runtime library's directory, when the environment's own
    /// `muru` is not used (section 8.3).
    pub pythonpath: Option<PathBuf>,
    /// The project's environment variables (section 10.8), over those
    /// the process already has.
    pub env: Vec<(String, String)>,
    /// What the process starts from in place of muructl's own
    /// environment, when the project runs from a clean one (section
    /// 8.7.4): the base and what `pass_env` names.
    pub base: Option<Vec<(String, String)>>,
    /// The application's places (issues 849 and 850), which the command
    /// is given as the application is.
    pub places: muru_controller::places::Places,
    /// What the project's secrets are bound to (issue 1185).
    pub secrets: std::sync::Arc<crate::secret_bindings::Bindings>,
}

/// The commands the project declares, read from its file as it is now
/// and checked as a release's are when it is created.
pub fn declared(project: &Path) -> Result<Vec<CommandSpec>, String> {
    let Some((path, table)) =
        muru_config::load_project(project).map_err(|error| error.to_string())?
    else {
        return Ok(Vec::new());
    };

    muru_controller::config::resolve_commands(&table.commands)
        .map_err(|error| format!("{}: {error}", path.display()))
}

/// What the project's application is called, as a development run names
/// it, else the directory.
pub fn label(project: &Path, entrypoint: Option<&str>) -> String {
    match entrypoint {
        Some(entrypoint) => crate::app_name(project, entrypoint),
        None => crate::project_name(project).unwrap_or_else(|| {
            project.file_name().map_or_else(
                || "default".to_owned(),
                |name| name.to_string_lossy().into_owned(),
            )
        }),
    }
}

/// The project's commands as `muructl command list` shows them, with no
/// application or release to name, for a command run on its own.
pub fn listed(project: &Path) -> Result<muru_proto::admin::v1::ListCommandsResponse, String> {
    let entrypoint = muru_config::load_project(project)
        .map_err(|error| error.to_string())?
        .and_then(|(_, table)| table.entrypoint);

    Ok(muru_proto::admin::v1::ListCommandsResponse {
        app: label(project, entrypoint.as_deref()),
        release: String::new(),
        commands: declared(project)?
            .iter()
            .map(|command| muru_controller::commands::info(command, None))
            .collect(),
    })
}

/// A declared command found for a request, with its inputs as given and
/// as resolved.
type Found = (
    CommandSpec,
    BTreeMap<String, String>,
    BTreeMap<String, String>,
);

/// The request checked against the project's declarations, without an
/// interpreter or a runtime library, so a mistake in it can be refused
/// before anything is provisioned. A secret store is the daemon's, so an
/// input named as an entry of one is refused. Gives the declared command
/// a request names, or none for a one-off.
pub fn check(project: &Path, request: &CommandRequest) -> Result<Option<Found>, String> {
    match request {
        CommandRequest::OneOff(argv) if argv.is_empty() => Err("no command was given".to_owned()),
        CommandRequest::OneOff(_) => Ok(None),
        CommandRequest::Declared {
            name,
            inputs,
            secret_inputs,
        } => {
            if let Some(input) = secret_inputs.keys().next() {
                return Err(format!(
                    "the input {input} names a secret store entry, and secret stores are the \
                     daemon's; give its value on standard input with --input-stdin {input}"
                ));
            }

            if !muru_config::PROJECT_FILES
                .iter()
                .any(|name| project.join(name).is_file())
            {
                return Err(format!(
                    "{} has no pyproject.toml or muru.toml to declare {name} in; to run a \
                     command of a release under the daemon, name its application first",
                    project.display()
                ));
            }

            let commands = declared(project)?;
            let subject = format!("the project in {}", project.display());
            let command = muru_controller::commands::find(&commands, name, &subject)?.clone();
            let values = muru_controller::commands::input_values(&command, inputs)?;
            Ok(Some((command, inputs.clone(), values)))
        }
    }
}

/// A command ready to start: the request checked against the project's
/// declarations, with the interpreter, environment and directory the
/// application is served with.
pub fn prepare(context: &Context, request: CommandRequest) -> Result<Prepared, String> {
    let declared_command = check(&context.project, &request)?;
    let (places, mut unset) = crate::places::variables(&context.places);

    // Issue 852: a command is no worker, and is a development run's only
    // when the run gave it the variable, whatever muructl inherited.

    unset.push(muru_controller::host::WORKER_ID_VARIABLE.to_owned());

    let development = muru_controller::host::DEVELOPMENT_VARIABLE;

    if !context.env.iter().any(|(name, _)| name == development) {
        unset.push(development.to_owned());
    }

    let env = muru_controller::commands::environment(
        context.env.clone(),
        &Interpreter {
            python: &context.python,
            runtime: context.pythonpath.as_deref(),
            pycache: None,
            bytecode: None,
            base: context.base.as_deref(),
            places: &places,
        },
        &context.app,
        &context.release,
        &context.project,
    );

    let prepared = Prepared {
        app: context.app.clone(),
        release: context.release.clone(),
        label: "exec".to_owned(),
        argv: Vec::new(),
        env,
        unset,
        clean: context.base.is_some(),
        cwd: context.project.clone(),
        identity: None,
        log: None,
        timeout: None,
        stop_timeout: muru_controller::commands::STOP_GRACE,
        declared: None,
        exclusive: false,
        inputs: String::new(),
        secrets: None,
    };

    match (declared_command, request) {
        (Some((command, given, values)), _) => {
            // Issue 1034: the command's own variables are one more table
            // over the project's, read by the code a daemon uses. A
            // secret is what the run binds its name to.

            let own = muru_controller::commands::values_without_stores(
                &muru_controller::commands::with_inputs(&command, &values)?,
                &context.project,
                &context.places,
                &|entry| {
                    context
                        .secrets
                        .deliver(entry)
                        .map_err(|error| format!("the command {}: {error}", command.name))
                },
            )?;

            muru_controller::commands::declared(
                prepared,
                &command,
                muru_controller::commands::Own {
                    values: own,
                    names: &context.places.of(&context.project),
                    secrets: &std::collections::BTreeSet::new(),
                },
                &given,
                &values,
                &context.python,
            )
            .map_err(|message| format!("the command {}: {message}", command.name))
        }
        (None, CommandRequest::OneOff(argv)) => Ok(Prepared {
            argv: muru_controller::commands::with_interpreter(argv, &context.python),
            ..prepared
        }),
        (None, CommandRequest::Declared { .. }) => {
            unreachable!("a declared command was found above")
        }
    }
}

/// The record of a command run through a development run or `muructl
/// serve`: its output joins the application's, on the terminal and in
/// what `muructl logs` shows, and its events are printed, as the run's
/// others are.
pub struct Printed {
    /// The run's recent output.
    pub logs: Logs,
}

impl Record for Printed {
    fn output(&self, label: &str, line: &str, stderr: bool) {
        let time = SystemTime::now();
        self.logs.push(time, &format!("[command {label}] {line}"));

        let stream = if stderr {
            muru_common::log::Stream::Stderr
        } else {
            muru_common::log::Stream::Stdout
        };
        muru_common::log::command_line(stream, time, label, line);
    }

    fn event(&self, kind: &str, _subject: &str, _level: &'static str, message: &str) {
        muru_common::muru_println!("{kind}: {message}");
    }
}

/// Start a command of the project and stream what it writes, for the
/// admin socket of a development run or `muructl serve`, keeping it among
/// the commands under way that the process's shutdown stops. A grace the
/// run names is used in place of the command's own.
pub fn run(
    context: &Context,
    request: CommandRequest,
    stop_timeout: Option<std::time::Duration>,
    record: Arc<dyn Record>,
    underway: &muru_controller::commands::Underway,
) -> Result<tokio::sync::mpsc::Receiver<muru_proto::admin::v1::CommandOutput>, String> {
    let mut prepared = prepare(context, request)?;

    if let Some(grace) = stop_timeout {
        prepared.stop_timeout = grace;
    }

    underway.run(prepared, record)
}

/// How a command finds the project when it runs on its own: the few
/// settings `muructl run` and `muructl serve` take for the same thing.
#[derive(Debug, Clone, Default, Args)]
pub struct ProjectArgs {
    /// The project directory, when no application is named; a relative
    /// path is taken from the directory the command runs in (default:
    /// MURU_SERVE_CHDIR, else the current directory).
    #[arg(long, value_name = "DIR")]
    pub chdir: Option<PathBuf>,

    /// The file of one deployment's settings that muructl serve reads
    /// over the project's, for a command that takes serve's way (also
    /// MURU_SERVE_CONFIG, which a command that takes run's way does not
    /// read); a relative path is taken from the directory the command
    /// runs in.
    #[arg(long, value_name = "FILE")]
    pub config: Option<PathBuf>,

    /// The interpreter a command run on its own uses; a relative path
    /// with a directory in it is the project's (default: as muructl
    /// serve and muructl run find it).
    #[arg(long, value_name = "PATH or VERSION")]
    pub python: Option<String>,

    /// Where the image holds the runtime library, for a command run on
    /// its own; a relative path is taken from the directory the command
    /// runs in (default: /opt/muru when it holds one).
    #[arg(long, value_name = "DIR")]
    pub runtime_dir: Option<PathBuf>,
}

impl ProjectArgs {
    /// The flag given, if any, for a refusal that names it.
    pub fn given(&self) -> Option<&'static str> {
        if self.chdir.is_some() {
            Some("--chdir")
        } else if self.config.is_some() {
            Some("--config")
        } else if self.python.is_some() {
            Some("--python")
        } else if self.runtime_dir.is_some() {
            Some("--runtime-dir")
        } else {
            None
        }
    }

    /// The project directory the flags and the environment name, as a
    /// run records its own.
    pub fn project(&self) -> PathBuf {
        let project = self
            .chdir
            .clone()
            .or_else(|| std::env::var_os("MURU_SERVE_CHDIR").map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("."));
        project.canonicalize().unwrap_or(project)
    }
}

/// The variable that chooses the way a command run on its own takes.
pub const COMMAND_AS_VARIABLE: &str = "MURU_COMMAND_AS";

/// What chose the way a command run on its own takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WayFrom {
    /// `--as`.
    Flag,
    /// `MURU_COMMAND_AS`.
    Variable,
    /// The build record at this path, of a deployment build.
    Record(PathBuf),
    /// Nothing: the run's way.
    Default,
}

/// The way a command run on its own takes (issue 1105): `--as`, else
/// `MURU_COMMAND_AS`, else serve's when the environment's build record
/// is a deployment build's, else the run's. `environment` is where the
/// record was looked for.
pub fn way(
    flag: Option<crate::places::Way>,
    variable: Option<&str>,
    record: Option<&muru_provision::Record>,
    environment: &Path,
) -> anyhow::Result<(crate::places::Way, WayFrom)> {
    use crate::places::Way;

    if let Some(way) = flag {
        return Ok((way, WayFrom::Flag));
    }

    if let Some(text) = variable.filter(|text| !text.trim().is_empty()) {
        let way = Way::parse(text)
            .ok_or_else(|| anyhow::anyhow!("{COMMAND_AS_VARIABLE}={text:?} is not run or serve"))?;
        return Ok((way, WayFrom::Variable));
    }

    match record {
        Some(record) if record.deployment() => Ok((
            Way::Serve,
            WayFrom::Record(muru_provision::record::path(environment)),
        )),
        _ => Ok((Way::Run, WayFrom::Default)),
    }
}

/// What a command run on its own runs with: the project, interpreter,
/// environment and runtime library found as `muructl serve` and `muructl
/// run` find them, and the places and clean environment settings of the
/// way it takes (issue 1105): `way`, the `--as` given, else as `way`
/// chooses it. The runtime library is the environment's own; else the
/// directory a setting names, the build record names, or the image's
/// default holds; else where a development run takes it. The request is
/// checked first, so a mistake in it is reported as itself rather than
/// as a runtime library that cannot be fetched.
pub async fn own(
    args: &ProjectArgs,
    way: Option<crate::places::Way>,
    request: &CommandRequest,
) -> anyhow::Result<Context> {
    let settings = crate::serve::command_settings(
        args.chdir.as_deref(),
        args.python.as_deref(),
        args.runtime_dir.as_deref(),
        |name| std::env::var(name).ok(),
    )?;

    let found = muru_config::load_project(&settings.project)?;
    let source = found.as_ref().map(|(path, _)| path.clone());
    anyhow::ensure!(
        settings.project.is_dir(),
        "{} is not a directory",
        settings.project.display()
    );

    let project = settings
        .project
        .canonicalize()
        .unwrap_or_else(|_| settings.project.clone());
    let table = found
        .as_ref()
        .map(|(_, table)| table.clone())
        .unwrap_or_default();
    check(&project, request).map_err(anyhow::Error::msg)?;

    let uv = muru_provision::Uv::find(None);
    let isolation = muru_provision::Isolation::default();

    let python = muru_provision::resolve(&muru_provision::Inputs {
        mode: muru_provision::Mode::Development,
        flag: settings.python.as_deref(),
        table: table.python.as_deref(),
        project: &project,
        always: false,
        uv: uv.as_ref(),
        isolation: &isolation,
    })?;

    // Issue 1105: the build record of the environment the command runs
    // with, which chooses its way unless --as or the variable does, and
    // which says it when it does.

    let environment = &python.probe.prefix;
    let record = muru_provision::Record::read(environment).map_err(anyhow::Error::msg)?;
    let variable = std::env::var(COMMAND_AS_VARIABLE).ok();
    let (way, from) = self::way(way, variable.as_deref(), record.as_ref(), environment)?;

    if let WayFrom::Record(path) = &from {
        muru_common::muru_eprintln!(
            "{} records a deployment build, so the command takes muructl serve's places and \
             settings; {COMMAND_AS_VARIABLE}=run, or --as run, gives it muructl run's",
            path.display()
        );
    }

    let image = settings
        .runtime_dir
        .clone()
        .or_else(|| {
            record
                .as_ref()
                .and_then(|record| record.runtime_dir.clone())
        })
        .or_else(|| {
            let default = PathBuf::from(crate::serve::DEFAULT_RUNTIME_DIR);
            default.join("muru").is_dir().then_some(default)
        });

    // The environment's own library needs neither the image's directory
    // nor a cache, which an arbitrary user in a container may not have.

    let library = match (crate::serve::environment_library(&python), &image) {
        (Some(own), _) => own,
        (None, Some(dir)) => crate::serve::runtime_library(&python, dir)?,
        (None, None) => crate::provision::runtime(&python.probe).await?,
    };

    let app = label(&project, table.entrypoint.as_deref());

    // Issue 1158: the serve file is serve's, so a command reads it only
    // when it takes serve's way, and one that takes the run's is told so
    // when the option names one. The variable is passed over there, as
    // the other MURU_SERVE_ variables are.

    let (places, base, secrets) = match way {
        crate::places::Way::Run => {
            anyhow::ensure!(
                args.config.is_none(),
                "--config names the file of muructl serve's settings, and this command takes \
                 muructl run's places and settings; give --as serve for it to take serve's"
            );

            // Issue 1185: the secrets as a run binds them.

            let mut secrets = crate::secret_bindings::Bindings::new(&format!(
                "{} [secrets]",
                muru_config::LOCAL_FILE
            ));

            if let Some((path, file)) = muru_config::load_local(&project, source.as_deref())? {
                secrets.layer(
                    &file.secrets,
                    path.parent().unwrap_or_else(|| Path::new(".")),
                    muru_config::LOCAL_FILE,
                );
            }

            let (places, base) = as_run(&project, &app, &table, source.as_deref())?;
            (places, base, secrets)
        }
        crate::places::Way::Serve => {
            let serve = crate::serve::serve_way(
                &project,
                found.as_ref(),
                args.config.as_deref(),
                |name| std::env::var(name).ok(),
            )?;
            let secrets =
                crate::serve::command_secrets(&project, args.config.as_deref(), |name| {
                    std::env::var(name).ok()
                })?;
            let (places, base) = as_serve(&project, &table, &serve)?;
            (places, base, secrets)
        }
    };

    // Issue 1246: the application the command's templates are filled
    // for. No release serves, so the release is empty, as MURU_RELEASE
    // is not set; the revision is the checkout's commit, or the one the
    // container was given.

    let revision = match way {
        crate::places::Way::Run => crate::release_metadata::commit(&project),
        crate::places::Way::Serve => std::env::var("MURU_SERVE_METADATA_COMMIT")
            .ok()
            .filter(|commit| !commit.is_empty()),
    };

    let places = places.for_app(crate::places::app(&app, "", revision));

    // Issue 1055: the templates see what Muru sets for the command, as a
    // daemon's do.

    let (place_variables, _) = crate::places::variables(&places);
    let set = muru_controller::commands::environment(
        Vec::new(),
        &Interpreter {
            python: &python.python,
            runtime: None,
            pycache: None,
            bytecode: None,
            base: base.as_deref(),
            places: &place_variables,
        },
        &app,
        "",
        &project,
    );

    let env = crate::places::env_values(
        &table.env,
        &project,
        &places,
        base.as_deref(),
        &set,
        &secrets,
    )
    .map_err(anyhow::Error::msg)?;

    Ok(Context {
        secrets: std::sync::Arc::new(secrets),
        app,
        release: String::new(),
        project,
        python: python.python.clone(),
        pythonpath: library.pythonpath.clone(),
        env,
        base,
        places,
    })
}

/// What a way gives a command run on its own: its places, and what it
/// starts from when its environment is clean.
type WayOf = (
    muru_controller::places::Places,
    Option<Vec<(String, String)>>,
);

/// The places and clean environment of a command that takes the run's
/// way: the places of the run beside it (issue 849), with the data
/// directory its run table names, muru.local.toml's over the project's,
/// as `muructl run` takes it without --data-dir (issue 859), and its
/// named places and vars as the run binds them without its options
/// (issues 1030 and 1042), made as the run makes them; and whether it
/// starts from a clean environment, the run's tables again (issue 1052).
/// Places that cannot be made are left out, with a line saying so
/// (issue 1105).
fn as_run(
    project: &Path,
    app: &str,
    table: &muru_config::ToolMuru,
    source: Option<&Path>,
) -> anyhow::Result<WayOf> {
    let local_file = muru_config::load_local(project, source)?;
    let local = local_file
        .as_ref()
        .map(|(_, file)| file.run.clone())
        .unwrap_or_default();
    let project_run = table.run.clone().unwrap_or_default();
    let run = project_run.layered(&local);

    let places = crate::places::for_run(project, app, run.data_dir.as_deref().map(Path::new));

    let local_tables = local_file.as_ref().map(|(path, file)| {
        (
            path.as_path(),
            crate::places::Tables {
                places: file.places.clone(),
                vars: file.vars.clone(),
            },
        )
    });

    let given = crate::places::run_given(
        project,
        &crate::places::Tables {
            places: project_run.places.clone(),
            vars: project_run.vars.clone(),
        },
        local_tables.as_ref().map(|(path, tables)| (*path, tables)),
        &crate::places::Tables::default(),
    )?;

    let mut places = crate::places::with_named(
        places,
        table,
        &given,
        &crate::places::uses(table, &table.static_dirs, &table.env),
        &crate::places::var_uses(table, &table.env),
        project,
        crate::places::Way::Run,
    )?;

    if let Some(line) = crate::places::make_for_command(&mut places)? {
        muru_common::muru_eprintln!("{line}");
    }

    let base = crate::clean_env::Start {
        clean: run.clean_env.unwrap_or(false),
        pass: run.pass_env.clone(),
        serve: false,
    }
    .checked()?
    .base();

    Ok((places, base))
}

/// The places and clean environment of a command that takes serve's way
/// (issue 1105), as `muructl serve` resolves them from its settings: a
/// data directory only when one is named, checked to be there and
/// writable, with its parts made in it; the static directory named or
/// `staticfiles` in the project, never made; the named places and vars
/// of serve's table and variables; and serve's clean environment
/// settings.
fn as_serve(
    project: &Path,
    table: &muru_config::ToolMuru,
    serve: &crate::serve::ServeWay,
) -> anyhow::Result<WayOf> {
    let places = crate::places::for_serve(project, &serve.places)?;

    let given = crate::places::serve_given(
        project,
        &table
            .serve
            .as_ref()
            .map(|serve| crate::places::Tables {
                places: serve.places.clone(),
                vars: serve.vars.clone(),
            })
            .unwrap_or_default(),
        &serve.files,
        &crate::places::Tables::of_serve_variables(std::env::vars()),
        &crate::places::Tables::default(),
    )?;

    let places = crate::places::with_named(
        places,
        table,
        &given,
        &crate::places::uses(table, &table.static_dirs, &table.env),
        &crate::places::var_uses(table, &table.env),
        project,
        crate::places::Way::Serve,
    )?;

    crate::places::check_volume(&places)?;
    crate::places::make(&places, 0o770, false)?;

    let base = crate::clean_env::Start {
        clean: serve.clean_env,
        pass: serve.pass_env.clone(),
        serve: false,
    }
    .checked()?
    .base();

    Ok((places, base))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(project: &Path) -> Context {
        Context {
            app: "shop".to_owned(),
            release: "r3".to_owned(),
            project: project.to_path_buf(),
            python: PathBuf::from("/venv/bin/python"),
            pythonpath: Some(PathBuf::from("/opt/muru")),
            env: vec![("SETTINGS".to_owned(), "shop.settings".to_owned())],
            secrets: Default::default(),
            base: None,
            places: muru_controller::places::Places {
                data: Some(muru_config::places::DataDirs::new(
                    PathBuf::from("/state/runs/shop-1/data"),
                    None,
                    None,
                )),
                static_dir: Some(PathBuf::from("/state/runs/shop-1/static")),
                ..Default::default()
            },
        }
    }

    fn project(commands: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("a directory");
        std::fs::write(
            dir.path().join("muru.toml"),
            format!("entrypoint = 'shop:application'\n{commands}"),
        )
        .expect("the project file");
        dir
    }

    fn value<'a>(prepared: &'a Prepared, name: &str) -> Option<&'a str> {
        prepared
            .env
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    #[test]
    fn a_declared_command_runs_with_what_the_application_is_served_with() {
        let dir = project(
            "[commands.migrate]\nrun = ['python', 'manage.py', 'migrate', '${input:target}', \
             '--settings=${env:SETTINGS}']\n\
             inputs.target = { default = 'head' }\ntimeout = '30m'\nexclusive = true\n",
        );
        let prepared = prepare(
            &context(dir.path()),
            CommandRequest::Declared {
                name: "migrate".to_owned(),
                inputs: BTreeMap::new(),
                secret_inputs: BTreeMap::new(),
            },
        )
        .expect("prepared");

        assert_eq!(
            prepared.argv,
            [
                "/venv/bin/python",
                "manage.py",
                "migrate",
                "head",
                "--settings=shop.settings"
            ]
        );
        assert_eq!(prepared.cwd, dir.path());
        assert_eq!(prepared.log, None);
        assert_eq!(prepared.timeout, Some(std::time::Duration::from_secs(1800)));
        assert!(prepared.exclusive);
        assert_eq!(value(&prepared, "SETTINGS"), Some("shop.settings"));
        assert_eq!(value(&prepared, "MURU_APP"), Some("shop"));
        assert_eq!(value(&prepared, "MURU_RELEASE"), Some("r3"));
        assert_eq!(value(&prepared, "MURU_COMMAND"), Some("migrate"));
        assert!(
            value(&prepared, "PYTHONPATH").is_some_and(|path| path.starts_with("/opt/muru")),
            "{:?}",
            prepared.env
        );

        // Issues 849 and 850: the run's places, which no value inherited
        // from the shell replaces.

        assert_eq!(
            value(&prepared, "MURU_DATA_DIR"),
            Some("/state/runs/shop-1/data")
        );
        assert_eq!(
            value(&prepared, "MURU_UPLOADS_DIR"),
            Some("/state/runs/shop-1/data/uploads")
        );
        assert_eq!(
            value(&prepared, "MURU_STATIC_DIR"),
            Some("/state/runs/shop-1/static")
        );
        assert_eq!(prepared.unset, ["MURU_WORKER_ID", "MURU_DEVELOPMENT"]);

        let mut without = context(dir.path());
        without.places = muru_controller::places::Places::default();
        let prepared = prepare(&without, CommandRequest::OneOff(vec!["true".to_owned()])).unwrap();
        assert_eq!(value(&prepared, "MURU_DATA_DIR"), None);
        assert_eq!(prepared.unset.len(), 6, "{:?}", prepared.unset);

        // Issue 852: a development run's command is told so, and none
        // inherits a worker's index.

        let mut development = context(dir.path());
        development
            .env
            .push(("MURU_DEVELOPMENT".to_owned(), "1".to_owned()));
        let prepared = prepare(
            &development,
            CommandRequest::OneOff(vec!["true".to_owned()]),
        )
        .unwrap();
        assert_eq!(value(&prepared, "MURU_DEVELOPMENT"), Some("1"));
        assert_eq!(prepared.unset, ["MURU_WORKER_ID"]);
    }

    #[test]
    fn a_command_of_a_clean_run_starts_from_the_base_alone() {
        // Issue 1052: the base is under the project's variables, and is
        // all the command has of the environment muructl was started
        // with.

        let dir = project("");
        let pair = |name: &str, value: &str| (name.to_owned(), value.to_owned());
        let mut clean = context(dir.path());
        clean.base = Some(vec![pair("TZ", "UTC"), pair("SETTINGS", "of the shell")]);

        let prepared = prepare(&clean, CommandRequest::OneOff(vec!["true".to_owned()])).unwrap();
        assert!(prepared.clean);
        assert_eq!(value(&prepared, "TZ"), Some("UTC"));
        assert_eq!(value(&prepared, "SETTINGS"), Some("shop.settings"));

        let passed_on = prepare(
            &context(dir.path()),
            CommandRequest::OneOff(vec!["true".to_owned()]),
        )
        .unwrap();
        assert!(!passed_on.clean);
        assert_eq!(value(&passed_on, "TZ"), None);
    }

    #[test]
    fn a_command_run_on_its_own_names_no_release() {
        let dir = project("");
        let mut context = context(dir.path());
        context.release = String::new();
        let prepared = prepare(
            &context,
            CommandRequest::OneOff(vec!["python3".to_owned(), "-V".to_owned()]),
        )
        .expect("prepared");

        assert_eq!(prepared.argv, ["/venv/bin/python", "-V"]);
        assert_eq!(value(&prepared, "MURU_RELEASE"), None);
        assert_eq!(
            value(&prepared, "MURU_RELEASE_DIR"),
            Some(dir.path().to_str().expect("a path"))
        );
    }

    #[test]
    fn what_cannot_be_run_says_why() {
        let dir = project("[commands.backup]\ncall = 'shop.ops:backup'\n");
        let run = |name: &str, secret: Option<&str>| {
            prepare(
                &context(dir.path()),
                CommandRequest::Declared {
                    name: name.to_owned(),
                    inputs: BTreeMap::new(),
                    secret_inputs: secret
                        .map(|input| (input.to_owned(), "vault/key".to_owned()))
                        .into_iter()
                        .collect(),
                },
            )
            .expect_err("refused")
        };

        let missing = run("migrate", None);
        assert!(
            missing.contains("has no command named migrate; it declares backup"),
            "{missing}"
        );
        assert!(missing.starts_with("the project in "), "{missing}");

        let secret = run("backup", Some("token"));
        assert!(secret.contains("--input-stdin token"), "{secret}");

        std::fs::write(
            dir.path().join("muru.toml"),
            "[commands.Bad]\nrun = ['x']\n",
        )
        .expect("the project file");
        let invalid = run("backup", None);
        assert!(invalid.contains("muru.toml: commands.Bad"), "{invalid}");
    }

    #[test]
    fn the_way_is_the_flag_the_variable_or_the_build_record() {
        use crate::places::Way;

        let environment = Path::new("/app/.venv");
        let record = |kind| muru_provision::Record {
            kind,
            muructl: "1.0.0".to_owned(),
            lock: String::new(),
            runtime_dir: None,
        };
        let deployment = record(muru_provision::record::Kind::Deployment);
        let development = record(muru_provision::record::Kind::Development);

        // Issue 1105: a deployment build's record chooses serve's way and
        // says where it is; a development build's, or none, the run's.

        assert_eq!(
            way(None, None, Some(&deployment), environment).unwrap(),
            (
                Way::Serve,
                WayFrom::Record(PathBuf::from("/app/.venv/muru.build.toml"))
            )
        );
        assert_eq!(
            way(None, None, Some(&development), environment).unwrap(),
            (Way::Run, WayFrom::Default)
        );
        assert_eq!(
            way(None, None, None, environment).unwrap(),
            (Way::Run, WayFrom::Default)
        );

        // The variable over the record, either way, and the flag over
        // both; an empty variable is not set.

        assert_eq!(
            way(None, Some("run"), Some(&deployment), environment).unwrap(),
            (Way::Run, WayFrom::Variable)
        );
        assert_eq!(
            way(None, Some("serve"), None, environment).unwrap(),
            (Way::Serve, WayFrom::Variable)
        );
        assert_eq!(
            way(Some(Way::Serve), Some("run"), None, environment).unwrap(),
            (Way::Serve, WayFrom::Flag)
        );
        assert_eq!(
            way(Some(Way::Run), None, Some(&deployment), environment).unwrap(),
            (Way::Run, WayFrom::Flag)
        );
        assert_eq!(
            way(None, Some(""), Some(&deployment), environment)
                .unwrap()
                .0,
            Way::Serve
        );

        let refused = way(None, Some("daemon"), None, environment).unwrap_err();
        assert_eq!(
            refused.to_string(),
            "MURU_COMMAND_AS=\"daemon\" is not run or serve"
        );
    }

    #[test]
    fn serves_way_has_a_data_directory_only_when_serve_names_one() {
        // Issue 1105: serve's places, as serve resolves them, with its
        // table's named places and its clean environment settings.

        let volume = tempfile::tempdir().unwrap();
        let dir = project("[places]\ndatasets = {}\n[serve.places]\ndatasets = 'sets'\n");
        std::fs::create_dir(dir.path().join("sets")).unwrap();
        let table = muru_config::load_project(dir.path()).unwrap().unwrap().1;

        let (places, base) =
            as_serve(dir.path(), &table, &crate::serve::ServeWay::default()).expect("serve's way");
        assert_eq!(places.data, None);
        assert_eq!(
            places.static_dir.as_deref(),
            Some(&*dir.path().join("staticfiles"))
        );
        assert!(!dir.path().join("staticfiles").exists());
        assert_eq!(places.named["datasets"].path, dir.path().join("sets"));
        assert_eq!(base, None);

        let named = crate::serve::ServeWay {
            places: crate::places::ServeDirs {
                data: Some(volume.path().display().to_string()),
                ..Default::default()
            },
            clean_env: true,
            pass_env: vec!["TZ".to_owned()],
            files: Vec::new(),
        };
        let (places, base) = as_serve(dir.path(), &table, &named).expect("serve's way");
        assert_eq!(places.data.unwrap().data, volume.path());
        assert!(volume.path().join("uploads").is_dir());
        assert!(base.is_some());

        let missing = crate::serve::ServeWay {
            places: crate::places::ServeDirs {
                data: Some("/nowhere/muru-data".to_owned()),
                ..Default::default()
            },
            ..Default::default()
        };
        let refused = as_serve(dir.path(), &table, &missing).unwrap_err();
        assert!(
            refused.to_string().contains("mount a volume there"),
            "{refused}"
        );
    }
}
