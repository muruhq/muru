//! Commands (design specification section 9.12): a process started with a
//! release's interpreter, environment, user and source directory, whose
//! output streams to the caller and into the release's log, and whose end
//! is recorded as an event. The daemon runs them for a release; a
//! development run, `muructl serve` and muructl on its own run them for
//! the project they serve or stand in, each recording a run its own way.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use muru_config::Bytecode;
use muru_proto::admin::v1 as pb;
use tokio::io::{AsyncBufReadExt as _, AsyncRead, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

use crate::host::Identity;
use crate::model::{CommandRun, CommandSpec, now_unix_ms};
use crate::secrets::SecretFiles;

/// How long a command told to stop, at its timeout or when its caller
/// goes away, gets before its session is killed, unless it declares its
/// own `stop_timeout` or the run names one (issue 997).
pub const STOP_GRACE: Duration = Duration::from_secs(10);

/// How often a stopping command's session is checked for processes left
/// in it, once the command's own process has ended and been reaped.
const SESSION_CHECK: Duration = Duration::from_millis(50);

/// How long the output of a stopped command is still read once nothing
/// is left of its session, for lines written before it ended. A process
/// that left the session and holds the output open is not waited for
/// past this. It is also how long a session sent SIGKILL is waited for.
const DRAIN: Duration = Duration::from_secs(1);

/// Where a run of a command is recorded, beyond the stream its caller
/// reads. The daemon keeps events and a record of each run, with its
/// output in a file of its own (`crate::runs`); a development run and
/// `muructl serve` write to their own output; a command muructl runs on
/// its own records nothing.
pub trait Record: Send + Sync {
    /// Whether runs are kept here, with an exclusive command's claim
    /// among them; otherwise the claim is this process's own.
    fn keeps_runs(&self) -> bool {
        false
    }

    /// The run is about to start: give it its id where runs are kept,
    /// and refuse it while another run holds an exclusive command's
    /// claim.
    fn begin(&self, _prepared: &Prepared) -> Result<Option<u64>, String> {
        Ok(None)
    }

    /// The run's process started, with this pid.
    fn started(&self, _run: Option<u64>, _pid: u32) {}

    /// A line the command wrote, or the last one saying how it ended.
    fn output(&self, _label: &str, _line: &str, _stderr: bool) {}

    /// The run started, finished or failed.
    fn event(&self, _kind: &str, _subject: &str, _level: &'static str, _message: &str) {}

    /// The run ended.
    fn ended(&self, _prepared: &Prepared, _run: Option<u64>, _ended: &CommandRun) {}
}

/// No record at all: the caller's stream is everything.
pub struct Unrecorded;

impl Record for Unrecorded {}

/// What a caller asks to run.
#[derive(Debug, Clone)]
pub enum CommandRequest {
    /// A one-off command: the program and its arguments.
    OneOff(Vec<String>),
    /// A command the release declares, with its inputs.
    Declared {
        /// Its name.
        name: String,
        /// Input values given.
        inputs: BTreeMap<String, String>,
        /// Inputs taken from a secret store, as STORE/KEY.
        secret_inputs: BTreeMap<String, String>,
    },
}

impl CommandRequest {
    /// What an admin API request asks to run: a declared command by
    /// name, or a one-off one, and not both.
    pub fn from_message(request: pb::RunCommandRequest) -> Result<Self, &'static str> {
        match (request.name.is_empty(), request.argv.is_empty()) {
            (true, false) => Ok(Self::OneOff(request.argv)),
            (false, true) => Ok(Self::Declared {
                name: request.name,
                inputs: request.inputs.into_iter().collect(),
                secret_inputs: request.secret_inputs.into_iter().collect(),
            }),
            (true, true) => Err("name the command to run"),
            (false, false) => Err("name a declared command or give a one-off one, not both"),
        }
    }
}

/// The grace a run's request names in place of the command's own, from
/// `--stop-timeout` (issue 997); none when it names none.
pub fn requested_stop_timeout(request: &pb::RunCommandRequest) -> Option<Duration> {
    (request.stop_timeout_ms > 0).then(|| Duration::from_millis(request.stop_timeout_ms))
}

/// The declared commands running now that run one at a time, by
/// application and name.
static EXCLUSIVE: LazyLock<Mutex<BTreeSet<(String, String)>>> =
    LazyLock::new(|| Mutex::new(BTreeSet::new()));

/// A claim on an exclusive command, given up when dropped.
struct Claim(Option<(String, String)>);

impl Drop for Claim {
    fn drop(&mut self) {
        if let Some(key) = self.0.take() {
            EXCLUSIVE
                .lock()
                .expect("exclusive commands poisoned")
                .remove(&key);
        }
    }
}

/// A command ready to start: everything the daemon resolved from the
/// release, so starting it needs nothing more from the daemon.
#[derive(Debug, Clone)]
pub struct Prepared {
    /// The application.
    pub app: String,
    /// The release it runs with.
    pub release: String,
    /// What the events and the log call it.
    pub label: String,
    /// The program and its arguments, run without a shell.
    pub argv: Vec<String>,
    /// The environment added to the daemon's own.
    pub env: Vec<(String, String)>,
    /// Variables of the daemon's own environment it does not inherit,
    /// unless `env` sets them.
    pub unset: Vec<String>,
    /// Whether `env` is the whole environment (section 8.7), as it is
    /// under the daemon, rather than laid over this process's own.
    pub clean: bool,
    /// The directory it runs in: the release's source.
    pub cwd: PathBuf,
    /// Whom it runs as, when the daemon is root and the application
    /// names a user (section 10.9).
    pub identity: Option<Identity>,
    /// The release's log, which its output is appended to; none where
    /// the record takes the output instead.
    pub log: Option<PathBuf>,
    /// How long it may run before it is stopped; no limit when absent.
    pub timeout: Option<Duration>,
    /// How long its session has after SIGTERM, however it is stopped,
    /// before it is killed: `STOP_GRACE` unless the command or the run
    /// names another.
    pub stop_timeout: Duration,
    /// The declared command's name, whose last run is recorded; none for
    /// a one-off command.
    pub declared: Option<String>,
    /// Whether it runs one at a time for the application.
    pub exclusive: bool,
    /// Its inputs as its events show them.
    pub inputs: String,
    /// The directory of its own secret files (section 10.8), removed when
    /// it ends, or when this is dropped without the run having started.
    pub secrets: Option<SecretFiles>,
}

impl Prepared {
    /// The subject of its events.
    pub fn subject(&self) -> String {
        format!("{}@{}", self.app, self.release)
    }

    /// The name its runs are kept under: the declared command's, or
    /// `exec` for a one-off command.
    pub fn run_name(&self) -> &str {
        self.declared.as_deref().unwrap_or("exec")
    }
}

/// The release's interpreter as its host runs it.
pub struct Interpreter<'a> {
    /// The interpreter.
    pub python: &'a Path,
    /// The runtime library directory to put first on PYTHONPATH, when
    /// the environment's own `muru` is not used (section 8.3).
    pub runtime: Option<&'a Path>,
    /// Where bytecode is written, when it is redirected (section 8.2).
    pub pycache: Option<&'a Path>,
    /// The release's bytecode setting (section 8.2); none where bytecode
    /// is left to Python and the environment, as in a development run.
    pub bytecode: Option<Bytecode>,
    /// What the process starts from under the daemon (section 8.7), from
    /// `passed_from_daemon`, and under a `muructl run` or a `muructl
    /// serve` told to start from a clean environment (section 8.7.4);
    /// none for one that passes on the environment it was started with.
    pub base: Option<&'a [(String, String)]>,
    /// The variables naming the places Muru provides the release (issues
    /// 849 and 850): its data directory, media and uploads parts and its
    /// directory of built static files, those it has. Muru alone sets
    /// them, so the release's own variables of those names are dropped.
    pub places: &'a [(String, String)],
}

/// The variables a release's processes take from the daemon's own
/// environment, whatever the daemon's configuration says (section 8.7).
const BASE_VARIABLES: &[&str] = &[
    "PATH", "HOME", "USER", "LOGNAME", "LANG", "LC_*", "TZ", "TMPDIR",
];

/// The variables of the base that say who the process runs as, which a
/// release run as another user takes from that user and not from the
/// daemon (section 8.7).
pub const ACCOUNT_VARIABLES: &[&str] = &["HOME", "USER", "LOGNAME"];

/// Whether a variable's name is matched by a name or `PREFIX*` pattern.
fn name_matches(name: &str, pattern: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => name.starts_with(prefix),
        None => name == pattern,
    }
}

/// Whether a `[daemon] pass_env` entry is well formed: a variable's name,
/// optionally with a `*` suffix, that is not Muru's own to set.
pub fn valid_pass_env(entry: &str) -> bool {
    let name = entry.strip_suffix('*').unwrap_or(entry);

    !name.is_empty() && crate::model::valid_env_name(name) && !name.starts_with("MURU_")
}

/// Check a `pass_env` list, the daemon's or a run's (sections 8.7 and
/// 8.7.4): every entry well formed, else which one is not and why.
pub fn check_pass_env(entries: &[String]) -> Result<(), String> {
    match entries.iter().find(|entry| !valid_pass_env(entry)) {
        Some(entry) => Err(format!(
            "pass_env: {entry:?} is not a variable name, optionally with a * suffix, or one \
             Muru sets itself"
        )),
        None => Ok(()),
    }
}

/// Section 8.7: what a release's processes start from under the daemon,
/// from the daemon's own `variables`: the base and whatever the daemon's
/// `pass_env` names, less what Muru alone sets and what the bytecode
/// setting says must not be inherited. A release run as another user has
/// that user's `HOME`, `USER` and `LOGNAME` in place of the daemon's.
pub fn passed_from_daemon(
    variables: impl IntoIterator<Item = (String, String)>,
    pass_env: &[String],
    bytecode: Option<Bytecode>,
    identity: Option<Identity>,
) -> Vec<(String, String)> {
    let not_inherited = not_inherited(bytecode);
    let mut passed: Vec<(String, String)> = variables
        .into_iter()
        .filter(|(name, _)| {
            !name.starts_with("MURU_")
                && !not_inherited.contains(name)
                && !(identity.is_some() && ACCOUNT_VARIABLES.contains(&name.as_str()))
                && (BASE_VARIABLES
                    .iter()
                    .any(|pattern| name_matches(name, pattern))
                    || pass_env.iter().any(|pattern| name_matches(name, pattern)))
        })
        .collect();

    if let Some(identity) = identity {
        passed.extend(identity.account());
    }

    passed
}

/// The variables of the daemon's own environment that a release's host
/// and commands do not inherit, though the release's own environment may
/// still set them (section 8.2). Under `redirect` and `source` that is
/// PYTHONDONTWRITEBYTECODE, which Python honours over the cache prefix,
/// so the shell the daemon was started from would otherwise turn the
/// release's bytecode off.
pub fn not_inherited(bytecode: Option<Bytecode>) -> Vec<String> {
    match bytecode {
        Some(Bytecode::Redirect | Bytecode::Source) => {
            vec!["PYTHONDONTWRITEBYTECODE".to_owned()]
        }
        Some(Bytecode::Off) | None => Vec::new(),
    }
}

/// A release's environment: the release's own variables over what the
/// process starts from, with its interpreter's directory first on PATH
/// (and VIRTUAL_ENV set when that is a virtual environment), the runtime
/// library first on PYTHONPATH, bytecode where the host has it, and the
/// MURU_ variables naming the application, release and source, which the
/// release's settings cannot override. Under the daemon this is the whole
/// environment (section 8.7).
pub fn environment(
    mut env: Vec<(String, String)>,
    interpreter: &Interpreter<'_>,
    app: &str,
    release: &str,
    source: &Path,
) -> Vec<(String, String)> {
    let inherited = |env: &[(String, String)], name: &str| {
        env.iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
            .or_else(|| match interpreter.base {
                Some(base) => base
                    .iter()
                    .find(|(key, _)| key == name)
                    .map(|(_, value)| value.clone()),
                None => std::env::var(name).ok(),
            })
            .filter(|value| !value.is_empty())
    };

    // A directory already first is not put there again, so that an
    // environment this built, as a development run's host has, can be
    // built over once more for a command or a service (issue 1055).

    let first = |directory: &Path, rest: Option<String>| {
        let directory = directory.display().to_string();

        match rest {
            Some(rest) if rest.split(':').next() == Some(directory.as_str()) => rest,
            Some(rest) => format!("{directory}:{rest}"),
            None => directory,
        }
    };

    let mut set = Vec::new();

    if let Some(bin) = interpreter.python.parent() {
        set.push(("PATH".to_owned(), first(bin, inherited(&env, "PATH"))));

        if let Some(root) = bin
            .parent()
            .filter(|root| root.join("pyvenv.cfg").is_file())
        {
            set.push(("VIRTUAL_ENV".to_owned(), root.display().to_string()));
        }
    }

    if let Some(runtime) = interpreter.runtime {
        set.push((
            "PYTHONPATH".to_owned(),
            first(runtime, inherited(&env, "PYTHONPATH")),
        ));
    }

    if let Some(prefix) = interpreter.pycache {
        set.push((
            "PYTHONPYCACHEPREFIX".to_owned(),
            prefix.display().to_string(),
        ));
    }

    if interpreter.bytecode == Some(Bytecode::Off) {
        set.push(("PYTHONDONTWRITEBYTECODE".to_owned(), "1".to_owned()));
    }

    set.push(("MURU_APP".to_owned(), app.to_owned()));

    // A command run for a project on its own has no release to name.

    if !release.is_empty() {
        set.push(("MURU_RELEASE".to_owned(), release.to_owned()));
    }

    set.push(("MURU_RELEASE_DIR".to_owned(), source.display().to_string()));
    set.extend(interpreter.places.iter().cloned());

    env.retain(|(name, _)| {
        !set.iter().any(|(key, _)| key == name)
            && !matches!(
                name.as_str(),
                "MURU_APP" | "MURU_RELEASE" | "MURU_RELEASE_DIR"
            )
            && !muru_config::places::is_variable(name)
    });

    env.extend(set);

    // What the process starts from, under the release's own and Muru's.

    match interpreter.base {
        Some(base) => over_base(base, env),
        None => env,
    }
}

/// Section 8.7: `env` laid over what a process starts from: the
/// variables of `base` that `env` does not set, then `env`, which is
/// then the whole environment. The step of `environment` that does it,
/// which a run's host is given its clean environment by too (section
/// 8.7.4).
pub fn over_base(
    base: &[(String, String)],
    mut env: Vec<(String, String)>,
) -> Vec<(String, String)> {
    let carried: Vec<(String, String)> = base
        .iter()
        .filter(|(name, _)| !env.iter().any(|(key, _)| key == name))
        .cloned()
        .collect();

    env.splice(0..0, carried);
    env
}

/// The value each template of a release's variables has (section 8.7.1,
/// issue 1031), with why one has none. `env` are the release's other
/// variables, already resolved; a reference to another variable is to
/// the environment `environment` builds from them, and one to the
/// template's own variable is to the entry below it, else to what the
/// process starts from. `names` gives a place's path and a var's value
/// for a variable.
pub fn template_values(
    env: &[(String, String)],
    specs: &[crate::model::EnvSpec],
    interpreter: &Interpreter<'_>,
    app: &str,
    release: &str,
    source: &Path,
    names: &dyn muru_config::templates::Names,
) -> Vec<(String, Result<String, String>)> {
    use muru_config::templates::lookup;

    let declared = crate::model::EnvSpec::declared_env(specs);
    let without = environment(env.to_vec(), interpreter, app, release, source);

    let inherited = |name: &str| match interpreter.base {
        Some(base) => lookup(base, name),
        None => std::env::var(name).ok(),
    };

    muru_config::templates::Resolver {
        declared: &declared,
        other: &|name| lookup(&without, name).or_else(|| inherited(name)),
        inherited: &inherited,
        references: muru_config::templates::References {
            scope: muru_config::templates::Scope::ENV,
            names,
            own: &muru_config::templates::no_own,
            secret: &muru_config::templates::no_secret,
        },
    }
    .values()
}

/// A release's environment as `environment` builds it, with the
/// templates among its variables resolved first (section 8.7.1): `env`
/// are its other variables, already resolved, and `specs` its variables
/// as recorded. Refused when a template has no value, saying why.
pub fn resolved_environment(
    mut env: Vec<(String, String)>,
    specs: &[crate::model::EnvSpec],
    interpreter: &Interpreter<'_>,
    app: &str,
    release: &str,
    source: &Path,
    names: &dyn muru_config::templates::Names,
) -> Result<Vec<(String, String)>, String> {
    if specs.iter().any(|entry| entry.template.is_some()) {
        for (name, value) in template_values(&env, specs, interpreter, app, release, source, names)
        {
            env.push((name, value?));
        }
    }

    Ok(environment(env, interpreter, app, release, source))
}

/// What one entry of an `env` table gives a process, as far as it can be
/// known with no secret store and no other variable at hand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Given {
    /// Its value: text as written, or a place's absolute path.
    Value(String),
    /// A secret, which a store resolves.
    Secret,
    /// A template, resolved once what it may refer to is known.
    Template,
}

/// What `entry` gives (section 8.7): the one reading of the value forms,
/// for every `env` table and every way of running, a release's, a
/// service's and a command's, under the daemon and without one. A place
/// is taken from `places`, a relative one within `source`.
pub fn given(
    entry: &crate::model::EnvSpec,
    source: &Path,
    places: &crate::places::Places,
) -> Result<Given, String> {
    if entry.template.is_some() {
        return Ok(Given::Template);
    }

    // An input's value is the run's, which `with_inputs` puts in its
    // place before a command's table comes here.

    if entry.input.is_some() {
        return Err(muru_config::input_elsewhere(&entry.name));
    }

    if let Some(place) = &entry.place {
        return places
            .env_value(source, &entry.name, place)
            .map(Given::Value);
    }

    if entry.is_secret() {
        return Ok(Given::Secret);
    }

    Ok(Given::Value(entry.value.clone().unwrap_or_default()))
}

/// What gives a secret's variables where there is no store.
pub type SecretValues<'a> =
    dyn Fn(&crate::model::EnvSpec) -> Result<Vec<(String, String)>, String> + 'a;

/// The values an `env` table gives where there is no secret store, as
/// in a development run, `muructl serve` and a command run on its own:
/// each entry that is text or a place, the templates left for
/// `templates::resolve_over`. A secret is what `secret` gives for its
/// entry (ADR 0123): the variable and its value, or `NAME_FILE` and a
/// path, from what the mode binds the secret's name to, or why it has
/// none.
pub fn values_without_stores(
    env: &[crate::model::EnvSpec],
    source: &Path,
    places: &crate::places::Places,
    secret: &SecretValues<'_>,
) -> Result<Vec<(String, String)>, String> {
    let mut values = Vec::with_capacity(env.len());

    for entry in env {
        match given(entry, source, places)? {
            Given::Value(value) => values.push((entry.name.clone(), value)),
            Given::Secret => values.extend(secret(entry)?),
            Given::Template => {}
        }
    }

    Ok(values)
}

/// The command line with `python` or `python3` as its program replaced by
/// the release's interpreter, which a system interpreter's directory on
/// PATH would not otherwise guarantee.
pub fn with_interpreter(mut argv: Vec<String>, python: &Path) -> Vec<String> {
    if let Some(program) = argv.first_mut()
        && matches!(program.as_str(), "python" | "python3")
    {
        *program = python.display().to_string();
    }

    argv
}

/// The declared command of that name, or why there is none.
pub fn find<'a>(
    commands: &'a [CommandSpec],
    name: &str,
    subject: &str,
) -> Result<&'a CommandSpec, String> {
    commands
        .iter()
        .find(|command| command.name == name)
        .ok_or_else(|| {
            let names: Vec<&str> = commands
                .iter()
                .map(|command| command.name.as_str())
                .collect();

            let declared = if names.is_empty() {
                "it declares none".to_owned()
            } else {
                format!("it declares {}", names.join(", "))
            };
            format!("{subject} has no command named {name}; {declared}")
        })
}

/// A declared command's own variables with each that is an input's
/// value (`{ input = "NAME" }`, section 9.12) given the value the run
/// has for it, as text. The rest are as declared: a secret and a place
/// are resolved by what reads the table next, and a template by
/// `declared`.
pub fn with_inputs(
    command: &CommandSpec,
    values: &BTreeMap<String, String>,
) -> Result<Vec<crate::model::EnvSpec>, String> {
    command
        .env
        .iter()
        .map(|entry| match &entry.input {
            Some(input) => {
                let value = values.get(input).ok_or_else(|| {
                    format!(
                        "env {}: input = {input:?} names no input of the command",
                        entry.name
                    )
                })?;

                Ok(crate::model::EnvSpec::plain(&entry.name, value))
            }
            None => Ok(entry.clone()),
        })
        .collect()
}

/// What each variable of a command's own table is given, for its
/// templates to be checked or resolved: as `EnvSpec::declared_env`, with
/// a variable whose value is a secret input a secret, which no template
/// and no argument may refer to.
pub fn declared_env(
    env: &[crate::model::EnvSpec],
    inputs: &[crate::model::CommandInputSpec],
) -> BTreeMap<String, Vec<muru_config::templates::Declared>> {
    use muru_config::templates::Declared;

    let secret = |entry: &crate::model::EnvSpec| {
        entry.input.as_ref().is_some_and(|name| {
            inputs
                .iter()
                .any(|input| &input.name == name && input.secret)
        })
    };

    env.iter()
        .map(|entry| {
            let declared = if secret(entry) {
                vec![Declared::Secret]
            } else {
                entry.declared()
            };

            (entry.name.clone(), declared)
        })
        .collect()
}

/// A declared command's own variables, on the way to `declared`: the
/// values of those that are no templates, from `with_inputs` and then
/// the secret stores and the places, and what a reference of its
/// templates and of its command line is resolved from.
pub struct Own<'a> {
    /// The variables that are text, a secret, a place or an input,
    /// resolved.
    pub values: Vec<(String, String)>,
    /// What gives a place its path and a var its value.
    pub names: &'a dyn muru_config::templates::Names,
    /// The variables whose values are secrets in the release's tables,
    /// under the command's own.
    pub secrets: &'a std::collections::BTreeSet<String>,
}

/// A declared command ready to start, from what every command of the
/// release runs with: its program and arguments, or the runtime
/// library's runner calling its callable with the inputs as keyword
/// arguments (those given or with a default, in MURU_COMMAND_INPUTS),
/// then its own variables over the release's and MURU_COMMAND.
///
/// Its own variables are one more `env` table laid over the release's
/// environment, `prepared.env`, as a service's are (issue 1034): the
/// templates among them are resolved against that environment by
/// `templates::resolve_over`. Every argument of `run` is a template too
/// (section 8.7.2, issue 1039), resolved by `templates::arguments`
/// against the environment the command starts with, its own variables
/// included, before MURU_COMMAND and MURU_COMMAND_INPUTS are set. Both
/// take the inputs through the one set of references, as
/// `${input:NAME}`.
pub fn declared(
    prepared: Prepared,
    command: &CommandSpec,
    own: Own<'_>,
    given: &BTreeMap<String, String>,
    values: &BTreeMap<String, String>,
    python: &Path,
) -> Result<Prepared, String> {
    use muru_config::templates;

    let input = |_: templates::Kind, name: &str| {
        let declared = command.inputs.iter().find(|input| input.name == name);

        match (declared, values.get(name)) {
            (Some(input), _) if input.secret => Err(format!(
                "names the secret input {name}, which is given whole, as an env value written \
                 {{ input = \"{name}\" }}"
            )),
            (Some(_), Some(value)) => Ok(value.clone()),
            _ => Err(format!(
                "has ${{input:{name}}}, which names no input of the command"
            )),
        }
    };

    let references = templates::References {
        scope: templates::Scope::COMMAND,
        names: own.names,
        own: &input,
        secret: &|name| own.secrets.contains(name),
    };

    let table = declared_env(&command.env, &command.inputs);
    let mut env = prepared.env.clone();

    for (variable, value) in templates::resolve_over(own.values, &table, &prepared.env, references)?
    {
        env.retain(|(name, _)| name != &variable);
        env.push((variable, value));
    }

    let argv = match &command.call {
        Some(target) => {
            let keywords: BTreeMap<&String, &String> = values
                .iter()
                .filter(|(name, _)| {
                    given.contains_key(*name)
                        || command
                            .inputs
                            .iter()
                            .any(|input| &input.name == *name && input.default.is_some())
                })
                .collect();
            env.push((
                "MURU_COMMAND_INPUTS".to_owned(),
                serde_json::to_string(&keywords).map_err(|error| error.to_string())?,
            ));
            vec![
                python.display().to_string(),
                "-m".to_owned(),
                "muru._command".to_owned(),
                target.clone(),
            ]
        }
        None => with_interpreter(
            templates::arguments("run", &command.run, &env, &table, references)?,
            python,
        ),
    };

    env.push(("MURU_COMMAND".to_owned(), command.name.clone()));

    Ok(Prepared {
        label: command.name.clone(),
        argv,
        env,
        timeout: command.timeout_ms.map(Duration::from_millis),
        stop_timeout: command
            .stop_timeout_ms
            .map_or(STOP_GRACE, Duration::from_millis),
        declared: Some(command.name.clone()),
        exclusive: command.exclusive,
        inputs: describe_inputs(command, values),
        ..prepared
    })
}

/// The value of each input for a run: those given, checked against the
/// declaration, then the defaults. An input that is not declared, a
/// required one missing or a value that does not match its pattern is
/// refused, naming the input but never a secret's value.
pub fn input_values(
    command: &CommandSpec,
    given: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, String> {
    if let Some(unknown) = given
        .keys()
        .find(|name| !command.inputs.iter().any(|input| &input.name == *name))
    {
        let known: Vec<&str> = command
            .inputs
            .iter()
            .map(|input| input.name.as_str())
            .collect();

        let known = if known.is_empty() {
            "it takes none".to_owned()
        } else {
            format!("it takes {}", known.join(", "))
        };
        return Err(format!(
            "{} has no input named {unknown}; {known}",
            command.name
        ));
    }

    let mut values = BTreeMap::new();

    for input in &command.inputs {
        let Some(value) = given.get(&input.name).or(input.default.as_ref()) else {
            if input.required {
                return Err(format!("{} needs the input {}", command.name, input.name));
            }

            values.insert(input.name.clone(), String::new());
            continue;
        };

        if let Some(pattern) = &input.pattern {
            let anchored = regex::Regex::new(&format!("^(?:{pattern})$"))
                .map_err(|error| format!("{}: input {}: {error}", command.name, input.name))?;

            if !anchored.is_match(value) {
                let shown = if input.secret {
                    "the value given".to_owned()
                } else {
                    format!("{value:?}")
                };
                return Err(format!(
                    "{} input {}: {shown} does not match {pattern}",
                    command.name, input.name
                ));
            }
        }

        values.insert(input.name.clone(), value.clone());
    }

    Ok(values)
}

/// The inputs as an event shows them: each name with its value, a
/// secret's as `***`.
pub fn describe_inputs(command: &CommandSpec, values: &BTreeMap<String, String>) -> String {
    command
        .inputs
        .iter()
        .filter_map(|input| {
            let value = values.get(&input.name)?;
            let shown = if input.secret { "***" } else { value.as_str() };
            Some(format!("{}={shown}", input.name))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// A declared command as the admin API lists it, with its last run when
/// one is kept.
pub fn info(command: &CommandSpec, last_run: Option<&CommandRun>) -> pb::CommandInfo {
    pb::CommandInfo {
        name: command.name.clone(),
        description: command.description.clone(),
        run: command.run.clone(),
        call: command.call.clone().unwrap_or_default(),
        inputs: command
            .inputs
            .iter()
            .map(|input| pb::CommandInputInfo {
                name: input.name.clone(),
                description: input.description.clone(),
                required: input.required,
                default: input.default.clone().unwrap_or_default(),
                pattern: input.pattern.clone().unwrap_or_default(),
                secret: input.secret,
            })
            .collect(),
        timeout: command
            .timeout_ms
            .map(|ms| muru_config::format_duration(Duration::from_millis(ms)))
            .unwrap_or_default(),
        exclusive: command.exclusive,
        schedule: command
            .schedule
            .as_ref()
            .map(crate::model::ScheduleSpec::describe)
            .unwrap_or_default(),
        next_run_unix_ms: command
            .schedule
            .as_ref()
            .and_then(|schedule| schedule.next_after(now_unix_ms()))
            .unwrap_or(0),
        gates: [
            crate::model::Gate::BeforeFork,
            crate::model::Gate::BeforePromote,
        ]
        .into_iter()
        .filter(|gate| command.gates(*gate))
        .map(|gate| gate.as_str().to_owned())
        .collect(),
        every_start: command.every_start,
        last_run: last_run.map(|run| pb::CommandRun {
            release: run.release.clone(),
            started_unix_ms: run.started_unix_ms,
            duration_ms: run.duration_ms,
            exit_code: run.exit_code,
            ok: run.ok,
            message: run.message.clone(),
        }),
    }
}

/// How a command ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ending {
    /// The exit status, or 128 plus the signal that killed it.
    pub(crate) code: i32,
    /// How it ended, as a sentence.
    pub(crate) message: String,
    /// Whether it succeeded.
    pub(crate) ok: bool,
}

/// A command running now, as `muructl status --processes` lists it
/// (section 13.10).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningCommand {
    /// Its pid.
    pub pid: u32,
    /// The application it runs for.
    pub app: String,
    /// The release it runs with.
    pub release: String,
    /// What the events call it.
    pub label: String,
}

/// The commands this process runs now.
static RUNNING: Mutex<Vec<RunningCommand>> = Mutex::new(Vec::new());

/// The commands this process runs now, the daemon's or a run's.
pub fn running() -> Vec<RunningCommand> {
    RUNNING.lock().expect("running commands poisoned").clone()
}

/// A command's place in `RUNNING`, given up when it ends.
struct Listed(u32);

impl Listed {
    fn new(command: RunningCommand) -> Self {
        let pid = command.pid;
        RUNNING
            .lock()
            .expect("running commands poisoned")
            .push(command);
        Self(pid)
    }
}

impl Drop for Listed {
    fn drop(&mut self) {
        RUNNING
            .lock()
            .expect("running commands poisoned")
            .retain(|command| command.pid != self.0);
    }
}

/// A command `run` started: what it writes, and a way to stop it while
/// that is still read.
pub struct Running {
    /// A message per line of output, and a last one saying how it ended.
    /// When it is dropped the command is stopped, as at its timeout,
    /// because its caller went away.
    pub output: mpsc::Receiver<pb::CommandOutput>,
    /// Stops the command for a caller that reads on to its end.
    pub stopper: Stopper,
}

/// What a caller asks of a command whose output it still reads.
enum Request {
    /// Stop it as at its timeout, for this reason.
    Stop(String),
    /// Kill its session at once.
    Kill,
}

/// Stops a command `run` started, while its caller goes on reading the
/// output, so the last message still says how it ended. Dropping it
/// leaves the command running.
#[derive(Clone)]
pub struct Stopper(mpsc::UnboundedSender<Request>);

impl Stopper {
    /// Stop the command as at its timeout: its session gets SIGTERM and,
    /// after the grace period, SIGKILL. `why` is how its end says why it
    /// was stopped, such as "muructl got SIGTERM".
    pub fn stop(&self, why: impl Into<String>) {
        let _ = self.0.send(Request::Stop(why.into()));
    }

    /// Kill the command's session at once, during the grace period of a
    /// stop or in place of one.
    pub fn kill(&self) {
        let _ = self.0.send(Request::Kill);
    }
}

/// Start the command and stream what it writes. An exclusive command
/// already running for the application is refused. A stopped command's
/// session gets its `stop_timeout` before it is killed.
pub fn run(prepared: Prepared, record: Arc<dyn Record>) -> Result<Running, String> {
    start(prepared, record).map(|(running, _, _)| running)
}

/// `run`, and the task that runs the command to its end, with the run's
/// id where runs are kept.
fn start(
    prepared: Prepared,
    record: Arc<dyn Record>,
) -> Result<(Running, tokio::task::JoinHandle<()>, Option<u64>), String> {
    let grace = prepared.stop_timeout;
    let secrets = prepared.secrets.clone();
    let run = record.begin(&prepared)?;

    // Where runs are kept, the claim is kept with them (issue 688);
    // otherwise it is this process's own.

    let claim = match (&prepared.declared, prepared.exclusive) {
        _ if record.keeps_runs() => Claim(None),
        (Some(name), true) => {
            let key = (prepared.app.clone(), name.clone());

            if !EXCLUSIVE
                .lock()
                .expect("exclusive commands poisoned")
                .insert(key.clone())
            {
                return Err(format!(
                    "{name} runs one at a time for {}, and a run is under way",
                    prepared.app
                ));
            }

            Claim(Some(key))
        }
        _ => Claim(None),
    };

    let (sender, output) = mpsc::channel(256);
    let (stopper, requests) = mpsc::unbounded_channel();

    let supervised = tokio::spawn(async move {
        supervise(prepared, record, run, sender, requests, grace).await;
        drop(claim);
        drop(secrets);
    });

    let running = Running {
        output,
        stopper: Stopper(stopper),
    };
    Ok((running, supervised, run))
}

/// How long `Underway::stop_all` waits for a command whose session it has
/// sent SIGKILL.
const KILLED_WAIT: Duration = Duration::from_secs(3);

/// The commands a process has running for its callers, kept so that its
/// shutdown can stop them and wait for them, rather than end with them
/// still running. A command is stopped as at its timeout, and its caller
/// hears how it ended.
#[derive(Clone, Default)]
pub struct Underway(Arc<Mutex<Runs>>);

/// A command under way: its stopper, the task that runs it to its end,
/// its run's id where runs are kept, and its grace after SIGTERM.
struct Kept {
    stopper: Stopper,
    supervised: tokio::task::JoinHandle<()>,
    run: Option<u64>,
    grace: Duration,
}

/// The commands under way, and whether the shutdown has begun.
#[derive(Default)]
struct Runs {
    /// Each command under way.
    runs: Vec<Kept>,
    /// The stoppers of the commands `stop_all` is stopping, for
    /// `kill_all`.
    stopping: Vec<Stopper>,
    /// Whether `stop_all` has been called, after which none is started.
    closed: bool,
}

impl Underway {
    /// Start the command, as `run` does, and keep it until it ends. A
    /// command is refused once the shutdown has begun.
    pub fn run(
        &self,
        prepared: Prepared,
        record: Arc<dyn Record>,
    ) -> Result<mpsc::Receiver<pb::CommandOutput>, String> {
        let mut runs = self.0.lock().expect("commands under way poisoned");

        if runs.closed {
            return Err("commands are not started while shutting down".to_owned());
        }

        let grace = prepared.stop_timeout;
        let (running, supervised, run) = start(prepared, record)?;
        runs.runs.retain(|kept| !kept.supervised.is_finished());
        runs.runs.push(Kept {
            stopper: running.stopper,
            supervised,
            run,
            grace,
        });
        Ok(running.output)
    }

    /// Stop the run with this id, as at its timeout, because of `why`;
    /// false when no run under way here has the id.
    pub fn stop_run(&self, run: u64, why: &str) -> bool {
        let underway = self.0.lock().expect("commands under way poisoned");

        let found = underway
            .runs
            .iter()
            .find(|kept| kept.run == Some(run) && !kept.supervised.is_finished());

        match found {
            Some(kept) => {
                kept.stopper.stop(why);
                true
            }
            None => false,
        }
    }

    /// Stop every command under way because of `why`, such as "muructl
    /// serve shut down", and wait for them to end. Each session gets
    /// SIGTERM, and SIGKILL at the end of its own grace period or at
    /// `deadline`, whichever comes first; with no deadline, a shutdown
    /// with no budget, each has its whole grace period.
    pub async fn stop_all(&self, why: &str, deadline: Option<tokio::time::Instant>) {
        let mut runs = {
            let mut underway = self.0.lock().expect("commands under way poisoned");
            underway.closed = true;
            let runs = std::mem::take(&mut underway.runs);
            underway.stopping = runs.iter().map(|kept| kept.stopper.clone()).collect();
            runs
        };

        // Each command's own grace ends its stop; the deadline is past
        // the longest of them when nothing else bounds the shutdown.

        let longest = runs.iter().map(|kept| kept.grace).max().unwrap_or_default();
        let deadline = deadline.unwrap_or_else(|| tokio::time::Instant::now() + longest);

        for kept in &runs {
            kept.stopper.stop(why);
        }

        for kept in &mut runs {
            let _ = tokio::time::timeout_at(deadline, &mut kept.supervised).await;
        }

        // What is still running at the deadline is killed, and given a
        // moment to end.

        for kept in &runs {
            if !kept.supervised.is_finished() {
                kept.stopper.kill();
            }
        }

        // A task that has finished has given its output, or has no need
        // to, and is not polled again.

        let killed_by = tokio::time::Instant::now() + KILLED_WAIT;

        for kept in &mut runs {
            if !kept.supervised.is_finished() {
                let _ = tokio::time::timeout_at(killed_by, &mut kept.supervised).await;
            }
        }
    }

    /// Kill the session of every command under way at once, those
    /// `stop_all` is stopping included, whose wait then ends as they do.
    pub fn kill_all(&self) {
        let underway = self.0.lock().expect("commands under way poisoned");

        for stopper in underway
            .runs
            .iter()
            .map(|kept| &kept.stopper)
            .chain(&underway.stopping)
        {
            stopper.kill();
        }
    }
}

/// The process to start: the program in the release's source, with its
/// prepared environment, the whole of it under the daemon (section 8.7),
/// otherwise over this process's own less what it does not inherit.
fn process(prepared: &Prepared) -> Command {
    let mut command = Command::new(&prepared.argv[0]);

    if prepared.clean {
        command.env_clear();
    }

    for name in &prepared.unset {
        command.env_remove(name);
    }

    command
        .args(&prepared.argv[1..])
        .current_dir(&prepared.cwd)
        .envs(prepared.env.iter().map(|(name, value)| (name, value)))
        .envs(crate::instance::variables())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    command
}

/// Run the command to its end, relaying its output and recording it.
async fn supervise(
    prepared: Prepared,
    record: Arc<dyn Record>,
    run: Option<u64>,
    sender: mpsc::Sender<pb::CommandOutput>,
    mut requests: mpsc::UnboundedReceiver<Request>,
    grace: Duration,
) {
    let subject = prepared.subject();
    let started = Instant::now();
    let started_unix_ms = now_unix_ms();
    let mut log = prepared.log.as_ref().and_then(|log| {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
            .ok()
    });

    let mut command = process(&prepared);

    // A session of its own, so stopping it reaches whatever it started,
    // as the user the release runs as.

    crate::host::own_session(&mut command, prepared.identity);

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            let ending = Ending {
                code: 127,
                message: format!("{} could not be started: {error}", prepared.argv[0]),
                ok: false,
            };
            record.event(
                "command.failed",
                &subject,
                "warning",
                &format!("{}: {}", prepared.label, ending.message),
            );
            record.output(&prepared.label, &ending.message, false);
            record.ended(
                &prepared,
                run,
                &command_run(&prepared, started_unix_ms, Duration::ZERO, &ending),
            );
            let _ = sender.send(finished(&prepared, &ending, run)).await;
            return;
        }
    };

    let pid = child.id().unwrap_or(0);
    record.started(run, pid);
    let _listed = Listed::new(RunningCommand {
        pid,
        app: prepared.app.clone(),
        release: prepared.release.clone(),
        label: prepared.label.clone(),
    });

    let with = if prepared.inputs.is_empty() {
        String::new()
    } else {
        format!(", with {}", prepared.inputs)
    };
    record.event(
        "command.started",
        &subject,
        "info",
        &format!("{}: started (pid {pid}){with}", prepared.label),
    );

    // Both streams arrive as lines on one channel, in the order written.

    let (lines_tx, mut lines) = mpsc::channel::<(bool, String)>(256);

    let mut readers = Vec::new();

    if let Some(stdout) = child.stdout.take() {
        readers.push(tokio::spawn(read_lines(stdout, false, lines_tx.clone())));
    }

    if let Some(stderr) = child.stderr.take() {
        readers.push(tokio::spawn(read_lines(stderr, true, lines_tx.clone())));
    }

    drop(lines_tx);

    let deadline = prepared
        .timeout
        .map(|timeout| tokio::time::Instant::now() + timeout);
    let timed_out = async {
        match deadline {
            Some(deadline) => tokio::time::sleep_until(deadline).await,
            None => std::future::pending().await,
        }
    };
    tokio::pin!(timed_out);

    // Relay lines until the command has ended. The command is stopped
    // when it outlives its timeout, when the caller asks or when the
    // caller goes away.
    //
    // The command's own process is reaped only once its streams have
    // closed or it is being stopped. Until then its pid, which is also
    // the session's process group id, cannot be given to another process,
    // so signalling the group reaches the command's session and nothing
    // else. Once it has been reaped, the group id stays the session's for
    // as long as anything is left in the session (POSIX does not reuse a
    // pid while a process group of that id exists). The session is then
    // checked every SESSION_CHECK and again just before SIGKILL, and
    // never signalled once found empty, so a signal could reach a
    // stranger only if the system handed out every other pid between the
    // session's last process ending and that check.

    let mut stopped: Option<String> = None;
    let mut stopping: Option<Stopping> = None;
    let mut caller_gone = false;
    let mut streams_open = true;
    let mut exited = false;
    let mut session_gone: Option<tokio::time::Instant> = None;
    let mut checks = tokio::time::interval(SESSION_CHECK);
    checks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        // A stopped command has ended once its own process has been
        // reaped, nothing is left of its session and its streams have
        // closed, or have been given DRAIN to.

        if stopping.is_some() && exited && session_gone.is_some() && !streams_open {
            break;
        }

        let kill_at = stopping
            .as_ref()
            .filter(|stopping| stopping.killed_at.is_none() && session_gone.is_none())
            .map(|stopping| stopping.kill_at);
        let drained_at = session_gone.map(|gone| gone + DRAIN);

        tokio::select! {
            line = lines.recv(), if streams_open => {
                let Some((stderr, line)) = line else {
                    streams_open = false;
                    continue;
                };

                if let Some(log) = log.as_mut() {
                    let time = muru_common::log::full(std::time::SystemTime::now());
                    let _ = writeln!(log, "{time} [command {}] {line}", prepared.label);
                }

                record.output(&prepared.label, &line, stderr);

                let message = pb::CommandOutput {
                    release: prepared.release.clone(),
                    line,
                    stderr,
                    ..Default::default()
                };

                if !caller_gone && sender.send(message).await.is_err() {
                    caller_gone = true;

                    if stopped.is_none() {
                        stopped = Some("its caller went away".to_owned());
                        stopping = Some(Stopping::start(pid, &mut child, grace));
                    }
                }
            }
            () = &mut timed_out, if stopped.is_none() => {
                let timeout = prepared.timeout.unwrap_or_default();
                stopped = Some(format!(
                    "it ran past its timeout of {}",
                    muru_config::format_duration(timeout)
                ));
                stopping = Some(Stopping::start(pid, &mut child, grace));
            }
            () = sender.closed(), if !caller_gone => {
                caller_gone = true;

                if stopped.is_none() {
                    stopped = Some("its caller went away".to_owned());
                    stopping = Some(Stopping::start(pid, &mut child, grace));
                }
            }

            // A stop asked for after an earlier one is the one under way,
            // which ends the run soon after the grace period at the latest.

            request = next_request(&mut requests) => match request {
                Request::Stop(why) => {
                    if stopped.is_none() {
                        stopped = Some(why);
                        stopping = Some(Stopping::start(pid, &mut child, grace));
                    }
                }
                Request::Kill => {
                    stopped.get_or_insert_with(|| "its caller had it killed".to_owned());
                    let stopping = stopping.get_or_insert_with(|| Stopping::start(pid, &mut child, grace));

                    if session_gone.is_none() && !stopping.kill(pid, &mut child, exited) {
                        session_gone = Some(tokio::time::Instant::now());
                    }
                }
            },

            // The command's own process, once it may be reaped. A command
            // that was not stopped has ended when it has.

            _ = child.wait(), if !exited && (stopping.is_some() || !streams_open) => {
                exited = true;

                match &stopping {
                    Some(stopping) => stopping.leader_gone(pid),
                    None => break,
                }
            }
            () = sleep_until(kill_at), if kill_at.is_some() => {
                let killed = stopping
                    .as_mut()
                    .is_some_and(|stopping| stopping.kill(pid, &mut child, exited));

                if !killed {
                    session_gone = Some(tokio::time::Instant::now());
                }
            }
            _ = checks.tick(), if stopping.is_some() && exited && session_gone.is_none() => {
                let given_up = stopping
                    .as_ref()
                    .and_then(|stopping| stopping.killed_at)
                    .is_some_and(|killed_at| killed_at.elapsed() >= DRAIN);

                if !session_left(pid) || given_up {
                    session_gone = Some(tokio::time::Instant::now());
                }
            }
            () = sleep_until(drained_at), if drained_at.is_some() && streams_open => {
                streams_open = false;
            }
        }
    }

    // A process that left the session may still hold the streams open.

    for reader in readers {
        reader.abort();
    }

    let took = started.elapsed();
    let ending = ending(child.wait().await, stopped, took);

    if let Some(log) = log.as_mut() {
        let time = muru_common::log::full(std::time::SystemTime::now());
        let _ = writeln!(
            log,
            "{time} [command {}] {}",
            prepared.label, ending.message
        );
    }

    record.output(&prepared.label, &ending.message, false);

    let (kind, level) = if ending.ok {
        ("command.finished", "info")
    } else {
        ("command.failed", "warning")
    };
    record.event(
        kind,
        &subject,
        level,
        &format!("{}: {}", prepared.label, ending.message),
    );

    record.ended(
        &prepared,
        run,
        &command_run(&prepared, started_unix_ms, took, &ending),
    );

    if !caller_gone {
        let _ = sender.send(finished(&prepared, &ending, run)).await;
    }
}

/// A run as it ended, for the record.
fn command_run(
    prepared: &Prepared,
    started_unix_ms: u64,
    took: Duration,
    ending: &Ending,
) -> CommandRun {
    CommandRun {
        release: prepared.release.clone(),
        started_unix_ms,
        duration_ms: took.as_millis() as u64,
        exit_code: ending.code,
        ok: ending.ok,
        message: ending.message.clone(),
    }
}

/// A stop of the command under way (issue 1016): its own process has
/// been sent SIGTERM, what is left of its session is sent SIGTERM once
/// that process has gone, and the session is sent SIGKILL at the end of
/// the grace period if anything is left of it by then. A worker's main
/// process so stops its pool itself, as it would as a container's only
/// process, and a shell's children are still asked to stop.
struct Stopping {
    /// When the session is sent SIGKILL.
    kill_at: tokio::time::Instant,
    /// When it was, if it has been.
    killed_at: Option<tokio::time::Instant>,
}

impl Stopping {
    /// Send the command's own process SIGTERM and start the grace period.
    fn start(pid: u32, child: &mut tokio::process::Child, grace: Duration) -> Self {
        if pid == 0 {
            let _ = child.start_kill();
        } else {
            crate::host::signal_process(pid, libc::SIGTERM);
        }

        Stopping {
            kill_at: tokio::time::Instant::now() + grace,
            killed_at: None,
        }
    }

    /// The command's own process has been reaped: send what is left of
    /// its session SIGTERM, unless it has been killed already.
    fn leader_gone(&self, pid: u32) {
        if self.killed_at.is_none() && session_left(pid) {
            crate::host::signal_group(pid, libc::SIGTERM);
        }
    }

    /// Send the command's session SIGKILL, unless its own process has
    /// been reaped and nothing is left of the session, when this returns
    /// false.
    fn kill(&mut self, pid: u32, child: &mut tokio::process::Child, exited: bool) -> bool {
        if exited && !session_left(pid) {
            return false;
        }

        signal_session(pid, child, libc::SIGKILL);
        self.killed_at.get_or_insert_with(tokio::time::Instant::now);
        true
    }
}

/// Send a signal to the command's session, or kill the command alone
/// when its pid is not known.
fn signal_session(pid: u32, child: &mut tokio::process::Child, signal: i32) {
    if pid == 0 {
        let _ = child.start_kill();
    } else {
        crate::host::signal_group(pid, signal);
    }
}

/// Whether anything is left in the command's session that could be
/// signalled.
fn session_left(pid: u32) -> bool {
    pid != 0 && crate::host::signal_group(pid, 0)
}

/// Sleep until the instant, or forever when there is none.
async fn sleep_until(instant: Option<tokio::time::Instant>) {
    match instant {
        Some(instant) => tokio::time::sleep_until(instant).await,
        None => std::future::pending().await,
    }
}

/// What the caller asks next, which never comes once it has dropped its
/// stopper.
async fn next_request(requests: &mut mpsc::UnboundedReceiver<Request>) -> Request {
    match requests.recv().await {
        Some(request) => request,
        None => std::future::pending().await,
    }
}

/// Send each line a stream carries, as text, until it closes.
async fn read_lines(
    stream: impl AsyncRead + Unpin,
    stderr: bool,
    lines: mpsc::Sender<(bool, String)>,
) {
    let mut reader = BufReader::new(stream);
    let mut buffer = Vec::new();

    loop {
        buffer.clear();

        match reader.read_until(b'\n', &mut buffer).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {
                let text = String::from_utf8_lossy(&buffer);
                let line = text.trim_end_matches(['\n', '\r']).to_owned();

                if lines.send((stderr, line)).await.is_err() {
                    return;
                }
            }
        }
    }
}

/// How the command ended, from its exit status and whether it was
/// stopped, and why.
pub(crate) fn ending(
    status: std::io::Result<std::process::ExitStatus>,
    stopped: Option<String>,
    took: Duration,
) -> Ending {
    use std::os::unix::process::ExitStatusExt as _;

    // Milliseconds for a quick command, whole seconds for the rest.

    let after = if took < Duration::from_secs(1) {
        muru_config::format_duration(Duration::from_millis(took.as_millis() as u64))
    } else {
        muru_config::format_duration(Duration::from_secs(took.as_secs_f64().round() as u64))
    };

    let status = match status {
        Ok(status) => status,
        Err(error) => {
            return Ending {
                code: 1,
                message: format!("its exit status could not be read: {error}"),
                ok: false,
            };
        }
    };

    let (code, how) = match (status.code(), status.signal()) {
        (Some(code), _) => (code, format!("exited with status {code}")),
        (None, Some(signal)) => (128 + signal, format!("was killed by signal {signal}")),
        (None, None) => (1, "ended".to_owned()),
    };

    match stopped {
        Some(why) => Ending {
            code,
            message: format!("stopped because {why}; it {how} after {after}"),
            ok: false,
        },
        None => Ending {
            code,
            message: format!("{how} after {after}"),
            ok: code == 0,
        },
    }
}

/// The last message of a command's stream, with its run's id where runs
/// are kept.
fn finished(prepared: &Prepared, ending: &Ending, run: Option<u64>) -> pb::CommandOutput {
    pb::CommandOutput {
        release: prepared.release.clone(),
        finished: true,
        exit_code: ending.code,
        message: ending.message.clone(),
        ok: ending.ok,
        run: run.unwrap_or(0),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::ExitStatusExt as _;
    use std::process::ExitStatus;
    use std::sync::Arc;

    use super::*;

    #[test]
    fn a_release_under_the_daemon_starts_from_the_base_and_what_is_passed() {
        let daemon = [
            ("PATH", "/usr/bin"),
            ("HOME", "/home/you"),
            ("LC_ALL", "C"),
            ("SHELL", "/bin/zsh"),
            ("HTTP_PROXY", "http://proxy"),
            ("AWS_REGION", "ap-southeast-2"),
            ("MURU_THING", "no"),
            ("PYTHONDONTWRITEBYTECODE", "1"),
        ]
        .map(|(name, value)| (name.to_owned(), value.to_owned()));
        let names = |pass: &[&str], bytecode| {
            let pass: Vec<String> = pass.iter().map(|name| (*name).to_owned()).collect();
            let mut names: Vec<String> = passed_from_daemon(daemon.clone(), &pass, bytecode, None)
                .into_iter()
                .map(|(name, _)| name)
                .collect();
            names.sort();
            names
        };

        assert_eq!(names(&[], None), ["HOME", "LC_ALL", "PATH"]);
        assert_eq!(
            names(&["HTTP_PROXY", "AWS_*"], None),
            ["AWS_REGION", "HOME", "HTTP_PROXY", "LC_ALL", "PATH"],
        );
        assert_eq!(
            names(&["PYTHON*"], Some(Bytecode::Redirect)),
            ["HOME", "LC_ALL", "PATH"],
            "what the release's bytecode setting does not inherit is not passed"
        );
    }

    #[test]
    fn a_release_run_as_another_user_has_that_users_account() {
        let daemon = [
            ("PATH", "/usr/bin"),
            ("HOME", "/home/daemon"),
            ("USER", "daemon-user"),
            ("LOGNAME", "daemon-user"),
        ]
        .map(|(name, value)| (name.to_owned(), value.to_owned()));
        let pass = vec!["HOME".to_owned(), "USER".to_owned()];
        let value = |passed: &[(String, String)], name: &str| {
            passed
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        };
        let identity = |uid| Identity {
            uid,
            gid: 0,
            umask: None,
        };

        // Without one the daemon's own are passed on; every system's
        // superuser is called root and has a home.

        let own = passed_from_daemon(daemon.clone(), &pass, None, None);
        assert_eq!(value(&own, "HOME").as_deref(), Some("/home/daemon"));

        let root = passed_from_daemon(daemon.clone(), &pass, None, Some(identity(0)));
        assert_eq!(value(&root, "USER").as_deref(), Some("root"));
        assert_eq!(value(&root, "LOGNAME").as_deref(), Some("root"));
        assert_ne!(value(&root, "HOME").as_deref(), Some("/home/daemon"));
        assert!(value(&root, "HOME").is_some_and(|home| home.starts_with('/')));
        assert_eq!(value(&root, "PATH").as_deref(), Some("/usr/bin"));
        assert_eq!(root.iter().filter(|(key, _)| key == "USER").count(), 1);

        // A user id with no entry is told nothing rather than the
        // daemon's own, which `pass_env` cannot bring back.

        let unknown = passed_from_daemon(daemon, &pass, None, Some(identity(0x7fff_fff0)));
        assert_eq!(value(&unknown, "HOME"), None);
        assert_eq!(value(&unknown, "USER"), None);
        assert_eq!(value(&unknown, "LOGNAME"), None);
    }

    #[test]
    fn the_release_declares_over_the_base_and_muru_over_the_release() {
        let base = vec![
            ("PATH".to_owned(), "/usr/bin".to_owned()),
            ("TZ".to_owned(), "UTC".to_owned()),
        ];
        let env = environment(
            vec![("TZ".to_owned(), "Australia/Sydney".to_owned())],
            &Interpreter {
                python: Path::new("/srv/env/bin/python"),
                runtime: None,
                pycache: None,
                bytecode: None,
                base: Some(&base),
                places: &[],
            },
            "shop",
            "r2",
            Path::new("/srv/shop"),
        );
        let get = |name: &str| {
            env.iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        };

        assert_eq!(get("PATH").as_deref(), Some("/srv/env/bin:/usr/bin"));
        assert_eq!(get("TZ").as_deref(), Some("Australia/Sydney"));
        assert_eq!(get("MURU_APP").as_deref(), Some("shop"));
    }

    #[test]
    fn only_well_formed_names_can_be_passed() {
        assert!(valid_pass_env("HTTP_PROXY"));
        assert!(valid_pass_env("AWS_*"));
        assert!(!valid_pass_env("*"));
        assert!(!valid_pass_env("MURU_THING"));
        assert!(!valid_pass_env("not a name"));

        // Issue 1052: one check for the daemon's list and a run's.

        let list = |entries: &[&str]| {
            check_pass_env(
                &entries
                    .iter()
                    .map(|entry| (*entry).to_owned())
                    .collect::<Vec<_>>(),
            )
        };
        assert_eq!(list(&["HTTP_PROXY", "AWS_*"]), Ok(()));
        assert_eq!(
            list(&["HOME", "MURU_HOME"]).unwrap_err(),
            "pass_env: \"MURU_HOME\" is not a variable name, optionally with a * suffix, or one \
             Muru sets itself"
        );
    }

    #[test]
    fn a_base_is_laid_under_what_is_set() {
        let pair = |name: &str, value: &str| (name.to_owned(), value.to_owned());
        let base = [pair("PATH", "/usr/bin"), pair("TZ", "UTC")];
        let env = vec![pair("TZ", "Australia/Sydney"), pair("SITE", "shop")];

        assert_eq!(
            over_base(&base, env),
            [
                pair("PATH", "/usr/bin"),
                pair("TZ", "Australia/Sydney"),
                pair("SITE", "shop")
            ]
        );
    }

    fn prepared(argv: &[&str], log: PathBuf) -> Prepared {
        Prepared {
            app: "shop".to_owned(),
            release: "r1".to_owned(),
            label: "exec".to_owned(),
            argv: argv.iter().map(|part| (*part).to_owned()).collect(),
            env: vec![("GREETING".to_owned(), "hello".to_owned())],
            unset: Vec::new(),
            clean: false,
            cwd: std::env::temp_dir(),
            identity: None,
            log: Some(log),
            timeout: None,
            stop_timeout: STOP_GRACE,
            declared: None,
            exclusive: false,
            inputs: String::new(),
            secrets: None,
        }
    }

    fn recorded() -> Arc<dyn Record> {
        let store = store();
        let logs = std::env::temp_dir().join(format!("muru-runs-{}", std::process::id()));
        let runs = crate::runs::Runs::new(
            store.clone(),
            crate::events::Events::new(store),
            logs.clone(),
            logs.join("sockets"),
            crate::runs::DEFAULT_KEEP,
        );
        Arc::new(runs.recorded(crate::runs::MANUAL, "you"))
    }

    fn store() -> Arc<crate::store::Store> {
        Arc::new(crate::store::Store::in_memory().expect("a store"))
    }

    /// A run's directory under `base`, with a secret file in it.
    fn delivered(base: &Path, name: &str) -> PathBuf {
        let dir = base.join(name);
        std::fs::create_dir_all(&dir).expect("the run's directory");
        std::fs::write(dir.join("TOKEN"), "swordfish").expect("a secret file");
        dir
    }

    /// The runs of a daemon whose relays bind their sockets under
    /// `sockets`.
    fn runs(sockets: PathBuf) -> crate::runs::Runs {
        let store = store();
        let logs = sockets.join("logs");

        crate::runs::Runs::new(
            store.clone(),
            crate::events::Events::new(store),
            logs,
            sockets,
            crate::runs::DEFAULT_KEEP,
        )
    }

    /// Issue 1038: what was delivered for a run goes with a run that
    /// never starts, whoever gives it up and wherever.
    #[tokio::test]
    async fn a_run_that_never_starts_leaves_no_secret_files() {
        let dir = tempfile::tempdir().expect("a directory");
        let files = dir.path().join("c");
        let log = dir.path().join("r1.log");

        // A prepared run given up, as a gate is when the one before it
        // fails: the directory goes with the last holder, and the
        // directory of the runs with it once it is empty.

        let first = delivered(&files, "a-0");
        let command = Prepared {
            secrets: Some(SecretFiles::new(first.clone())),
            ..prepared(&["true"], log.clone())
        };
        let gate = command.clone();
        drop(command);
        assert!(first.join("TOKEN").is_file(), "a holder is left");
        drop(gate);
        assert!(!files.exists(), "nothing is left of it");

        // A detached run refused after it was prepared, because a run of
        // its exclusive command is under way.

        let runs = runs(dir.path().join("sockets"));
        let exclusive = |secrets: Option<SecretFiles>| Prepared {
            declared: Some("migrate".to_owned()),
            exclusive: true,
            secrets,
            ..prepared(&["true"], log.clone())
        };
        runs.recorded(crate::runs::MANUAL, "you")
            .begin(&exclusive(None))
            .expect("the first run begins");

        let second = delivered(&files, "a-1");
        let refused = runs
            .start_detached(
                exclusive(Some(SecretFiles::new(second.clone()))),
                crate::runs::MANUAL,
                "you",
                Path::new("/nonexistent/muructl"),
            )
            .await
            .expect_err("one run at a time");
        assert!(refused.contains("runs one at a time"), "{refused}");
        assert!(!files.exists(), "nothing is left of it");

        // A directory that is kept, as a detached run's is once it has
        // started, is its record's to remove.

        let third = delivered(&files, "a-2");
        let kept = SecretFiles::new(third.clone());
        kept.keep();
        drop(kept);
        assert!(third.join("TOKEN").is_file());
    }

    /// Issue 1038: a daemon that starts removes the directories of runs
    /// that are over, which a daemon that was killed left, and leaves
    /// those of the runs still under way.
    #[test]
    fn a_starting_daemon_removes_the_directories_no_run_owns() {
        let dir = tempfile::tempdir().expect("a directory");
        let files = dir.path().join("c");
        let sockets = dir.path().join("sockets");
        let runs = runs(sockets.clone());

        let live = delivered(&files, "a-0");
        let held = SecretFiles::new(live.clone());
        held.keep();
        runs.recorded(crate::runs::MANUAL, "you")
            .begin(&Prepared {
                secrets: Some(held),
                ..prepared(&["true"], dir.path().join("r1.log"))
            })
            .expect("the run begins");

        let stale = delivered(&files, "a-1");
        let live_socket = delivered(&sockets, "a-0");
        let stale_socket = delivered(&sockets, "a-1");

        runs.remove_stale(&files);
        assert!(live.join("TOKEN").is_file());
        assert!(live_socket.is_dir());
        assert!(!stale.exists());
        assert!(!stale_socket.exists());

        // With no run under way nothing is left, the directories of the
        // runs included.

        let other = self::runs(dir.path().join("other"));
        delivered(&dir.path().join("other"), "b-0");
        other.remove_stale(&files);
        assert!(!files.exists());
        assert!(!dir.path().join("other").exists());
    }

    async fn collect(mut receiver: mpsc::Receiver<pb::CommandOutput>) -> Vec<pb::CommandOutput> {
        let mut messages = Vec::new();

        while let Some(message) = receiver.recv().await {
            messages.push(message);
        }

        messages
    }

    #[test]
    fn the_environment_puts_the_interpreter_and_runtime_library_first() {
        let dir = tempfile::tempdir().expect("a directory");
        let bin = dir.path().join("venv").join("bin");
        std::fs::create_dir_all(&bin).expect("bin");
        std::fs::write(dir.path().join("venv").join("pyvenv.cfg"), "").expect("pyvenv.cfg");
        let python = bin.join("python");
        let runtime = dir.path().join("runtime");
        let release = vec![
            ("PATH".to_owned(), "/usr/bin".to_owned()),
            ("PYTHONPATH".to_owned(), "/srv/lib".to_owned()),
            ("MURU_APP".to_owned(), "spoofed".to_owned()),
            ("DATABASE_URL".to_owned(), "sqlite://".to_owned()),
        ];
        let env = environment(
            release,
            &Interpreter {
                python: &python,
                runtime: Some(&runtime),
                pycache: None,
                bytecode: Some(Bytecode::Off),
                base: None,
                places: &[],
            },
            "shop",
            "r2",
            Path::new("/srv/shop"),
        );
        let get = |name: &str| {
            env.iter()
                .filter(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
                .collect::<Vec<_>>()
        };

        assert_eq!(get("PATH"), [format!("{}:/usr/bin", bin.display())]);
        assert_eq!(
            get("PYTHONPATH"),
            [format!("{}:/srv/lib", runtime.display())]
        );
        assert_eq!(
            get("VIRTUAL_ENV"),
            [dir.path().join("venv").display().to_string()]
        );
        assert_eq!(get("PYTHONDONTWRITEBYTECODE"), ["1"]);
        assert_eq!(get("MURU_APP"), ["shop"]);
        assert_eq!(get("MURU_RELEASE"), ["r2"]);
        assert_eq!(get("MURU_RELEASE_DIR"), ["/srv/shop"]);
        assert_eq!(get("DATABASE_URL"), ["sqlite://"]);

        // Built over once more, as a development run's command is over
        // its host's environment (issue 1055), the directories are not
        // put first a second time, and the release is the new one.

        let again = environment(
            env.clone(),
            &Interpreter {
                python: &python,
                runtime: Some(&runtime),
                pycache: None,
                bytecode: Some(Bytecode::Off),
                base: None,
                places: &[],
            },
            "shop",
            "r3",
            Path::new("/srv/shop"),
        );
        let get_again = |name: &str| {
            again
                .iter()
                .filter(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
                .collect::<Vec<_>>()
        };

        assert_eq!(get_again("PATH"), get("PATH"));
        assert_eq!(get_again("PYTHONPATH"), get("PYTHONPATH"));
        assert_eq!(get_again("MURU_RELEASE"), ["r3"]);
    }

    #[test]
    fn the_bytecode_setting_holds_over_an_inherited_dont_write_bytecode() {
        let log = std::env::temp_dir().join("r2.log");

        // What the process does with the daemon's PYTHONDONTWRITEBYTECODE:
        // none when it inherits it, Some(None) when it is removed, and
        // Some(value) when it is set.

        let given = |release: &[(&str, &str)], bytecode: Option<Bytecode>| {
            let release = release
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect();
            let env = environment(
                release,
                &Interpreter {
                    python: Path::new("/srv/env/bin/python"),
                    runtime: None,
                    pycache: None,
                    bytecode,
                    base: None,
                    places: &[],
                },
                "shop",
                "r2",
                Path::new("/srv/shop"),
            );
            let prepared = Prepared {
                env,
                unset: not_inherited(bytecode),
                ..prepared(&["true"], log.clone())
            };

            process(&prepared)
                .as_std()
                .get_envs()
                .find(|(name, _)| *name == "PYTHONDONTWRITEBYTECODE")
                .map(|(_, value)| value.map(|value| value.to_string_lossy().into_owned()))
        };

        let set = Some(Some("1".to_owned()));

        assert_eq!(given(&[], Some(Bytecode::Redirect)), Some(None));
        assert_eq!(given(&[], Some(Bytecode::Source)), Some(None));
        assert_eq!(given(&[], Some(Bytecode::Off)), set);
        assert_eq!(given(&[], None), None);
        assert_eq!(
            given(
                &[("PYTHONDONTWRITEBYTECODE", "1")],
                Some(Bytecode::Redirect)
            ),
            set
        );
    }

    #[test]
    fn python_names_the_release_interpreter() {
        let python = Path::new("/srv/env/bin/python3.13");
        let argv = |parts: &[&str]| {
            parts
                .iter()
                .map(|part| (*part).to_owned())
                .collect::<Vec<_>>()
        };

        assert_eq!(
            with_interpreter(argv(&["python", "manage.py", "migrate"]), python),
            argv(&["/srv/env/bin/python3.13", "manage.py", "migrate"])
        );
        assert_eq!(
            with_interpreter(argv(&["python3", "-V"]), python)[0],
            "/srv/env/bin/python3.13"
        );
        assert_eq!(
            with_interpreter(argv(&["flask", "routes"]), python)[0],
            "flask"
        );
    }

    fn declared() -> CommandSpec {
        let input = |name: &str| crate::model::CommandInputSpec {
            name: name.to_owned(),
            description: String::new(),
            required: false,
            default: None,
            pattern: None,
            secret: false,
        };

        CommandSpec {
            name: "add-user".to_owned(),
            description: String::new(),
            run: vec!["add".to_owned(), "${input:username}".to_owned()],
            call: None,
            env: Vec::new(),
            inputs: vec![
                crate::model::CommandInputSpec {
                    required: true,
                    pattern: Some("[a-z]+".to_owned()),
                    ..input("username")
                },
                crate::model::CommandInputSpec {
                    default: Some("staff".to_owned()),
                    ..input("role")
                },
                crate::model::CommandInputSpec {
                    secret: true,
                    pattern: Some("\\S{8,}".to_owned()),
                    ..input("password")
                },
                input("note"),
            ],
            timeout_ms: None,
            stop_timeout_ms: None,
            exclusive: false,
            schedule: None,
            before_fork: false,
            before_promote: false,
            every_start: false,
        }
    }

    #[test]
    fn a_schedule_falls_due_at_its_local_time_across_a_daylight_saving_change() {
        let schedule = crate::model::ScheduleSpec {
            cron: Some("30 3 * * *".to_owned()),
            timezone: Some("Australia/Sydney".to_owned()),
            ..Default::default()
        };

        // Daylight saving ended in Sydney at 03:00 on 5 April 2026, AEDT
        // (UTC+11) becoming AEST (UTC+10): 03:30 on the 4th is 16:30 UTC
        // on the 3rd, and 03:30 on the 5th, after the change, 17:30 UTC
        // on the 4th.

        let noon_on_the_3rd_utc = 1775217600000;
        let before = schedule.next_after(noon_on_the_3rd_utc).unwrap();
        let after = schedule.next_after(before).unwrap();

        assert_eq!(before, 1775233800000, "2026-04-03T16:30:00Z");
        assert_eq!(after, 1775323800000, "2026-04-04T17:30:00Z");

        // No cron expression, as for at_boot alone, is never due.

        let at_boot = crate::model::ScheduleSpec {
            at_boot: true,
            ..Default::default()
        };
        assert_eq!(at_boot.next_after(before), None);
    }

    #[test]
    fn inputs_are_checked_against_the_declaration() {
        let command = declared();
        let given = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect::<BTreeMap<_, _>>()
        };

        let values = input_values(&command, &given(&[("username", "bob")])).expect("valid");
        assert_eq!(values["role"], "staff");
        assert_eq!(values["note"], "");

        assert_eq!(
            input_values(&command, &given(&[])),
            Err("add-user needs the input username".to_owned())
        );
        assert!(
            input_values(&command, &given(&[("username", "Bob1")]))
                .unwrap_err()
                .contains("\"Bob1\" does not match")
        );
        assert!(
            input_values(&command, &given(&[("username", "bob"), ("colour", "red")]))
                .unwrap_err()
                .contains("no input named colour; it takes username, role, password, note")
        );

        // A secret's value is never repeated, in an error or an event.

        let short = input_values(
            &command,
            &given(&[("username", "bob"), ("password", "hunter2")]),
        )
        .unwrap_err();
        assert!(!short.contains("hunter2"), "{short}");

        let values = input_values(
            &command,
            &given(&[("username", "bob"), ("password", "correct horse")]),
        );
        assert!(values.is_err(), "a space is not \\S");

        let values = input_values(
            &command,
            &given(&[("username", "bob"), ("password", "correcthorse")]),
        )
        .expect("valid");
        assert_eq!(
            describe_inputs(&command, &values),
            "username=bob, role=staff, password=***, note="
        );
    }

    /// A command's own variables as they reach `declared` where there is
    /// no secret store.
    fn own<'a>(command: &CommandSpec, values: &BTreeMap<String, String>) -> Own<'a> {
        let specs = with_inputs(command, values).expect("inputs");

        Own {
            values: values_without_stores(
                &specs,
                Path::new("/srv/shop"),
                &crate::places::Places::default(),
                &|entry| Err(format!("{} is a secret", entry.name)),
            )
            .expect("values"),
            names: &muru_config::templates::NoNames,
            secrets: &NO_SECRETS,
        }
    }

    /// No variable of the release under a command is a secret.
    static NO_SECRETS: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();

    /// A variable given an input's value.
    fn of_input(name: &str, input: &str) -> crate::model::EnvSpec {
        crate::model::EnvSpec {
            value: None,
            input: Some(input.to_owned()),
            ..crate::model::EnvSpec::plain(name, "")
        }
    }

    #[test]
    fn a_commands_env_is_one_more_table_over_the_releases() {
        use crate::model::EnvSpec;

        use muru_config::templates::Scope;

        let places = crate::places::Places {
            named: BTreeMap::from([(
                "models".to_owned(),
                muru_config::places::Named {
                    path: PathBuf::from("/srv/models"),
                    create: muru_config::places::Create::No,
                    mode: None,
                    base: muru_config::places::Base::Path,
                },
            )]),
            vars: BTreeMap::from([("queue".to_owned(), "shop-default".to_owned())]),
            ..Default::default()
        };
        let source = Path::new("/srv/shop");
        let place = places.of(source);

        let mut base = prepared(&[], PathBuf::from("/dev/null"));
        base.env = vec![
            ("PATH".to_owned(), "/usr/bin".to_owned()),
            ("SETTINGS".to_owned(), "{\"debug\": true}".to_owned()),
            ("REGION".to_owned(), "from-the-release".to_owned()),
        ];

        let templated =
            |name: &str, text: &str| EnvSpec::templated(Scope::COMMAND, name, text).unwrap();

        let mut command = declared();
        command.run = vec![
            "python".to_owned(),
            "add.py".to_owned(),
            "--cache=${place:models}/cache/${input:username}".to_owned(),
            "--region=${env:REGION}".to_owned(),
            "--who=${env:WHO}".to_owned(),
            "--note=${input:note}{username}$$5".to_owned(),
        ];
        command.env = vec![
            templated("WHO", "${input:username}@shop"),
            EnvSpec::plain("BRACES", "{username}"),
            of_input("ROLE", "role"),
            of_input("PASSWORD", "password"),
            EnvSpec {
                value: None,
                place: Some("models:".to_owned()),
                ..EnvSpec::plain("MODELS", "")
            },
            templated("CACHE", "${place:models}/cache/${input:username}/$$5{{x}}"),
            templated("PATH", "${place:models}/bin:${env:PATH}"),
            templated("COPY", "${env:SETTINGS} for ${env:WHO} as ${env:ROLE}"),
            EnvSpec::plain("REGION", "from-the-command"),
        ];

        let given = BTreeMap::from([
            ("username".to_owned(), "bob".to_owned()),
            ("password".to_owned(), "correcthorse".to_owned()),
        ]);
        let values = input_values(&command, &given).expect("valid");
        let specs = with_inputs(&command, &values).expect("inputs");

        // An input's value is in its variable's place before the table
        // is read further.

        assert_eq!(specs[2], EnvSpec::plain("ROLE", "staff"));

        // A secret is not text: nothing fills it, and with no store it
        // is refused by the variable's name.

        let mut with_secret = specs.clone();
        with_secret.push(EnvSpec {
            value: None,
            secret_store: Some("vault".to_owned()),
            secret_key: Some("token".to_owned()),
            ..EnvSpec::plain("TOKEN", "")
        });
        assert_eq!(
            values_without_stores(&with_secret, source, &places, &|entry| Err(format!(
                "{} is a secret",
                entry.name
            )))
            .unwrap_err(),
            "TOKEN is a secret"
        );

        // What a store gave is laid in as it is, braces and all.

        let mut own =
            values_without_stores(&specs, source, &places, &|_| Ok(Vec::new())).expect("values");
        own.push(("TOKEN".to_owned(), "s3cr{et".to_owned()));

        let ready = super::declared(
            base,
            &command,
            Own {
                values: own,
                names: &place,
                secrets: &NO_SECRETS,
            },
            &given,
            &values,
            Path::new("/srv/env/bin/python"),
        )
        .expect("ready");

        let value = |name: &str| muru_config::templates::lookup(&ready.env, name).unwrap();

        // A template has its input, a place its path, and a template
        // its places, a dollar sign for two, and the release's value of
        // its own variable. Text is text, and so are braces anywhere:
        // the form that named an input with them is not read.

        assert_eq!(value("WHO"), "bob@shop");
        assert_eq!(value("BRACES"), "{username}");
        assert_eq!(value("ROLE"), "staff");
        assert_eq!(value("PASSWORD"), "correcthorse");
        assert_eq!(value("MODELS"), "/srv/models");
        assert_eq!(value("CACHE"), "/srv/models/cache/bob/$5{{x}}");
        assert_eq!(value("PATH"), "/srv/models/bin:/usr/bin");

        // A reference brings in a value as it is, and the command's own
        // variable is the one with its input in place.

        assert_eq!(value("COPY"), "{\"debug\": true} for bob@shop as staff");
        assert_eq!(value("TOKEN"), "s3cr{et");

        // Every argument is a template with the same references: a
        // place, an input, and a variable of the environment the command
        // starts with, its own table's value over the release's. An
        // input that is not given is empty.

        assert_eq!(
            ready.argv,
            [
                "/srv/env/bin/python",
                "add.py",
                "--cache=/srv/models/cache/bob",
                "--region=from-the-command",
                "--who=bob@shop",
                "--note={username}$5",
            ]
        );

        // The command's table stands over the release's, once.

        assert_eq!(value("REGION"), "from-the-command");
        assert_eq!(
            ready
                .env
                .iter()
                .filter(|(name, _)| name == "REGION")
                .count(),
            1
        );

        // A template that refers to a variable no one sets is refused
        // when the command is prepared, by its variable.

        let refused = |command: &CommandSpec, secrets: &[&str]| {
            let secrets = secrets.iter().map(|name| (*name).to_owned()).collect();
            let mut base = prepared(&[], PathBuf::from("/dev/null"));
            base.env = vec![("DB_PASSWORD".to_owned(), "hunter2".to_owned())];

            super::declared(
                base,
                command,
                Own {
                    values: vec![("PASSWORD".to_owned(), "correcthorse".to_owned())],
                    names: &place,
                    secrets: &secrets,
                },
                &given,
                &values,
                Path::new("/srv/env/bin/python"),
            )
            .unwrap_err()
        };

        command.env = vec![templated("LOST", "${env:NOWHERE}")];
        let error = refused(&command, &[]);
        assert!(error.contains("env LOST"), "{error}");
        assert!(error.contains("which is not set"), "{error}");

        // So is an argument that does, by its key.

        command.env = Vec::new();
        command.run = vec!["add".to_owned(), "--to=${env:NOWHERE}".to_owned()];
        assert_eq!(
            refused(&command, &[]),
            "run: the argument \"--to=${env:NOWHERE}\" refers to ${env:NOWHERE}, which is not set"
        );

        // No secret reaches a command line: not a variable the release
        // makes one, not one of the command's own, and not a variable
        // that is a secret input. None of them shows the value.

        command.run = vec!["add".to_owned(), "${env:DB_PASSWORD}".to_owned()];
        let error = refused(&command, &["DB_PASSWORD"]);
        assert!(error.contains("whose value is a secret"), "{error}");
        assert!(!error.contains("hunter2"), "{error}");

        command.env = vec![of_input("PASSWORD", "password")];
        command.run = vec!["add".to_owned(), "${env:PASSWORD}".to_owned()];
        let error = refused(&command, &[]);
        assert!(error.contains("whose value is a secret"), "{error}");
        assert!(!error.contains("correcthorse"), "{error}");

        command.run = vec!["add".to_owned(), "${input:password}".to_owned()];
        let error = refused(&command, &[]);
        assert!(error.contains("names the secret input password"), "{error}");
        assert!(!error.contains("correcthorse"), "{error}");

        // Nor does a template take one, the release's or an input's.

        command.run = vec!["add".to_owned()];
        command.env = vec![templated("URL", "db://${env:DB_PASSWORD}@db")];
        assert!(refused(&command, &["DB_PASSWORD"]).contains("whose value is a secret"));

        command.env = vec![
            of_input("PASSWORD", "password"),
            templated("URL", "db://${env:PASSWORD}@db"),
        ];
        assert!(refused(&command, &[]).contains("whose value is a secret"));

        // The command's own text over a release's secret is no secret.

        command.env = vec![EnvSpec::plain("DB_PASSWORD", "public")];
        command.run = vec!["add".to_owned(), "${env:DB_PASSWORD}".to_owned()];
        let secrets = std::collections::BTreeSet::from(["DB_PASSWORD".to_owned()]);

        let ready = super::declared(
            prepared(&[], PathBuf::from("/dev/null")),
            &command,
            Own {
                values: vec![("DB_PASSWORD".to_owned(), "public".to_owned())],
                names: &place,
                secrets: &secrets,
            },
            &given,
            &values,
            Path::new("/srv/env/bin/python"),
        )
        .expect("ready");
        assert_eq!(ready.argv, ["add", "public"]);
    }

    #[test]
    fn a_declared_command_gets_its_inputs_in_place() {
        let python = Path::new("/srv/env/bin/python");
        let base = || {
            let mut base = prepared(&[], PathBuf::from("/dev/null"));
            base.env = vec![("PASSWORD".to_owned(), "from-the-release".to_owned())];
            base
        };
        let mut command = declared();
        command.run = vec![
            "python".to_owned(),
            "add.py".to_owned(),
            "--user=${input:username}".to_owned(),
        ];
        command.env = vec![of_input("PASSWORD", "password")];
        command.timeout_ms = Some(5_000);
        command.stop_timeout_ms = Some(40_000);
        let given = BTreeMap::from([
            ("username".to_owned(), "bob".to_owned()),
            ("password".to_owned(), "correcthorse".to_owned()),
        ]);
        let values = input_values(&command, &given).expect("valid");

        let ready = super::declared(
            base(),
            &command,
            own(&command, &values),
            &given,
            &values,
            python,
        )
        .expect("ready");
        assert_eq!(ready.argv, ["/srv/env/bin/python", "add.py", "--user=bob"]);
        assert_eq!(ready.label, "add-user");
        assert_eq!(ready.declared.as_deref(), Some("add-user"));
        assert_eq!(ready.timeout, Some(Duration::from_secs(5)));
        assert_eq!(ready.stop_timeout, Duration::from_secs(40));
        assert!(
            ready
                .env
                .contains(&("PASSWORD".to_owned(), "correcthorse".to_owned()))
        );
        assert!(
            !ready
                .env
                .iter()
                .any(|(_, value)| value == "from-the-release")
        );
        assert!(
            ready
                .env
                .contains(&("MURU_COMMAND".to_owned(), "add-user".to_owned()))
        );
        assert!(ready.inputs.contains("password=***"), "{}", ready.inputs);

        // A callable gets the inputs given or defaulted, as JSON.

        command.run = Vec::new();
        command.call = Some("shop.ops:add".to_owned());
        let ready = super::declared(
            base(),
            &command,
            own(&command, &values),
            &given,
            &values,
            python,
        )
        .expect("ready");
        assert_eq!(
            ready.argv,
            ["/srv/env/bin/python", "-m", "muru._command", "shop.ops:add"]
        );
        let inputs = ready
            .env
            .iter()
            .find(|(name, _)| name == "MURU_COMMAND_INPUTS")
            .map(|(_, value)| {
                serde_json::from_str::<BTreeMap<String, String>>(value).expect("JSON")
            })
            .expect("the inputs");
        assert_eq!(
            inputs.keys().map(String::as_str).collect::<Vec<_>>(),
            ["password", "role", "username"]
        );
    }

    #[test]
    fn an_ending_says_how_and_after_how_long() {
        let took = Duration::from_millis(125_400);
        let ok = ending(Ok(ExitStatus::from_raw(0)), None, took);
        assert_eq!((ok.code, ok.ok), (0, true));
        assert_eq!(
            ok.message,
            format!(
                "exited with status 0 after {}",
                muru_config::format_duration(Duration::from_secs(125))
            )
        );

        let quick = ending(Ok(ExitStatus::from_raw(0)), None, Duration::from_millis(42));
        assert_eq!(quick.message, "exited with status 0 after 42ms");

        let failed = ending(Ok(ExitStatus::from_raw(3 << 8)), None, took);
        assert_eq!((failed.code, failed.ok), (3, false));

        let killed = ending(
            Ok(ExitStatus::from_raw(libc::SIGTERM)),
            Some("it ran past its timeout of 1s".to_owned()),
            took,
        );
        assert_eq!(killed.code, 128 + libc::SIGTERM);
        assert!(!killed.ok);
        assert!(
            killed.message.starts_with(
                "stopped because it ran past its timeout of 1s; it was killed by signal"
            )
        );
    }

    #[tokio::test]
    async fn output_streams_in_lines_and_the_end_comes_last() {
        let dir = tempfile::tempdir().expect("a directory");
        let log = dir.path().join("r1.log");
        let receiver = run(
            prepared(
                &["sh", "-c", "echo $GREETING; echo oops >&2; exit 2"],
                log.clone(),
            ),
            recorded(),
        )
        .expect("started")
        .output;
        let messages = collect(receiver).await;

        let lines: Vec<(bool, &str)> = messages
            .iter()
            .filter(|message| !message.finished)
            .map(|message| (message.stderr, message.line.as_str()))
            .collect();
        assert!(lines.contains(&(false, "hello")), "{lines:?}");
        assert!(lines.contains(&(true, "oops")), "{lines:?}");

        let last = messages.last().expect("a last message");
        assert!(last.finished);
        assert_eq!(last.exit_code, 2);
        assert!(!last.ok);
        assert!(
            last.message.starts_with("exited with status 2 after"),
            "{}",
            last.message
        );

        let written = std::fs::read_to_string(&log).expect("the log");
        assert!(written.contains("[command exec] hello"), "{written}");
    }

    #[tokio::test]
    async fn a_command_past_its_timeout_is_stopped() {
        let dir = tempfile::tempdir().expect("a directory");
        let mut command = prepared(&["sleep", "30"], dir.path().join("r1.log"));
        command.timeout = Some(Duration::from_millis(200));
        let messages = collect(run(command, recorded()).expect("started").output).await;

        let last = messages.last().expect("a last message");
        assert!(last.finished);
        assert_eq!(last.exit_code, 128 + libc::SIGTERM);
        assert!(!last.ok);
        assert!(
            last.message.contains("ran past its timeout"),
            "{}",
            last.message
        );
    }

    #[tokio::test]
    async fn a_command_that_exits_with_0_once_stopped_has_not_succeeded() {
        let dir = tempfile::tempdir().expect("a directory");
        let mut command = prepared(
            &[
                "sh",
                "-c",
                "trap 'exit 0' TERM; while :; do sleep 0.1; done",
            ],
            dir.path().join("r1.log"),
        );
        command.timeout = Some(Duration::from_millis(200));
        let messages = collect(run(command, recorded()).expect("started").output).await;

        let last = messages.last().expect("a last message");
        assert_eq!(last.exit_code, 0);
        assert!(!last.ok);
        assert!(
            last.message.starts_with(
                "stopped because it ran past its timeout of 200ms; it exited with status 0"
            ),
            "{}",
            last.message
        );
    }

    #[tokio::test]
    async fn a_command_stopped_by_its_caller_ends_saying_why() {
        let dir = tempfile::tempdir().expect("a directory");
        let mut running = run(
            prepared(
                &["sh", "-c", "echo started; exec sleep 30"],
                dir.path().join("r1.log"),
            ),
            recorded(),
        )
        .expect("started");

        // The stop comes once the command is running, and the output is
        // read on to its end.

        let first = running.output.recv().await.expect("a line");
        assert_eq!(first.line, "started");
        running.stopper.stop("muructl got SIGTERM");
        let messages = collect(running.output).await;

        let last = messages.last().expect("a last message");
        assert!(last.finished);
        assert_eq!(last.exit_code, 128 + libc::SIGTERM);
        assert!(
            last.message
                .starts_with("stopped because muructl got SIGTERM; it was killed by signal 15"),
            "{}",
            last.message
        );
    }

    /// A grace period no run that should end before it comes near, on
    /// however slow a machine.
    const LONG_GRACE: Duration = Duration::from_secs(30);

    /// A grace period short enough for a test of what happens at its end.
    const SHORT_GRACE: Duration = Duration::from_secs(1);

    /// Long enough for a run to end that should, short of LONG_GRACE.
    const ENDS_IN: Duration = Duration::from_secs(10);

    /// Start the command with this grace after SIGTERM.
    fn run_with_grace(
        prepared: Prepared,
        record: Arc<dyn Record>,
        grace: Duration,
    ) -> Result<Running, String> {
        run(
            Prepared {
                stop_timeout: grace,
                ..prepared
            },
            record,
        )
    }

    #[tokio::test]
    async fn a_command_that_ignores_sigterm_is_killed_when_its_caller_asks() {
        let dir = tempfile::tempdir().expect("a directory");
        let mut running = run_with_grace(
            prepared(
                &[
                    "sh",
                    "-c",
                    "trap '' TERM; echo started; while :; do sleep 1; done",
                ],
                dir.path().join("r1.log"),
            ),
            recorded(),
            LONG_GRACE,
        )
        .expect("started");

        // Asked to stop, it would hold out for the grace period; the kill
        // that follows ends it long before that.

        let first = running.output.recv().await.expect("a line");
        assert_eq!(first.line, "started");
        running.stopper.stop("muructl got SIGINT");
        tokio::time::sleep(Duration::from_millis(100)).await;
        running.stopper.kill();
        let messages = tokio::time::timeout(ENDS_IN, collect(running.output))
            .await
            .expect("the kill ended the command before the grace period did");

        let last = messages.last().expect("a last message");
        assert_eq!(last.exit_code, 128 + libc::SIGKILL);
        assert!(
            last.message
                .starts_with("stopped because muructl got SIGINT; it was killed by signal 9"),
            "{}",
            last.message
        );
    }

    /// A command whose session has another process, which writes its pid
    /// to `member` and keeps running: past SIGTERM when `ignores_term`,
    /// and with its output closed unless `holds_output`.
    fn with_member(dir: &Path, member: &Path, ignores_term: bool, holds_output: bool) -> Prepared {
        let trap = if ignores_term { "trap : TERM; " } else { "" };

        let redirect = if holds_output {
            ""
        } else {
            "exec >/dev/null 2>&1; "
        };

        let script = format!(
            "{trap}echo $$ > {}; {redirect}while :; do sleep 0.1; done",
            member.display()
        );

        prepared(
            &["sh", "-c", "sh -c \"$1\" & exec sleep 30", "sh", &script],
            dir.join("r1.log"),
        )
    }

    /// The pid a process writes to the file, once it has: the process has
    /// done what it does before writing it.
    async fn pid_in(path: &Path) -> u32 {
        for _ in 0..200 {
            let written = std::fs::read_to_string(path).unwrap_or_default();

            if let Ok(pid) = written.trim().parse() {
                return pid;
            }

            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        panic!("no pid in {}", path.display());
    }

    /// Whether a process is gone within ENDS_IN. A process left in a
    /// stopped command's session is reaped by init, not here.
    async fn gone(pid: u32) -> bool {
        let deadline = Instant::now() + ENDS_IN;

        while Instant::now() < deadline {
            if !crate::host::alive(pid) {
                return true;
            }

            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        false
    }

    #[tokio::test]
    async fn a_session_member_past_sigterm_is_killed_at_the_end_of_the_grace_period() {
        // Holding the output, it would keep the run going; with it
        // closed, it would be left running once the command had ended.

        for holds_output in [true, false] {
            let dir = tempfile::tempdir().expect("a directory");
            let member = dir.path().join("member.pid");
            let running = run_with_grace(
                with_member(dir.path(), &member, true, holds_output),
                recorded(),
                SHORT_GRACE,
            )
            .expect("started");
            let pid = pid_in(&member).await;

            let stopped = Instant::now();
            running.stopper.stop("muructl got SIGTERM");
            let messages = tokio::time::timeout(LONG_GRACE, collect(running.output))
                .await
                .expect("the run ended");
            let took = stopped.elapsed();

            let last = messages.last().expect("a last message");
            assert_eq!(last.exit_code, 128 + libc::SIGTERM, "{}", last.message);
            assert!(
                last.message.contains("muructl got SIGTERM"),
                "{}",
                last.message
            );
            assert!(
                took >= SHORT_GRACE,
                "holding its output {holds_output}, the run ended {took:?} after the stop"
            );
            assert!(gone(pid).await, "holding its output {holds_output}");
        }
    }

    #[tokio::test]
    async fn a_session_that_ends_on_sigterm_ends_the_run_without_the_grace_period() {
        let dir = tempfile::tempdir().expect("a directory");
        let member = dir.path().join("member.pid");
        let running = run_with_grace(
            with_member(dir.path(), &member, false, false),
            recorded(),
            LONG_GRACE,
        )
        .expect("started");
        let pid = pid_in(&member).await;

        running.stopper.stop("muructl got SIGTERM");
        let messages = tokio::time::timeout(ENDS_IN, collect(running.output))
            .await
            .expect("the run ended before the grace period did");

        let last = messages.last().expect("a last message");
        assert!(
            last.message.contains("muructl got SIGTERM"),
            "{}",
            last.message
        );
        assert!(gone(pid).await);
    }

    #[tokio::test]
    async fn sigterm_goes_to_the_command_first_and_to_its_session_once_it_has_gone() {
        // Issue 1016: a worker's main process stops its pool itself, so a
        // member of its session hears of the stop only once it has gone.

        let dir = tempfile::tempdir().expect("a directory");
        let heard = dir.path().join("heard");
        let member = dir.path().join("member.pid");
        let script = format!(
            "trap 'echo command >> {heard}; sleep 0.5; echo command-done >> {heard}; exit 0' TERM; \
             sh -c 'trap \"echo member >> {heard}; exit 0\" TERM; echo $$ > {member}; \
             while :; do sleep 0.1; done' & \
             while :; do sleep 0.1; done",
            heard = heard.display(),
            member = member.display(),
        );
        let running = run_with_grace(
            prepared(&["sh", "-c", &script], dir.path().join("r1.log")),
            recorded(),
            LONG_GRACE,
        )
        .expect("started");
        let pid = pid_in(&member).await;

        running.stopper.stop("muructl got SIGTERM");
        let messages = tokio::time::timeout(ENDS_IN, collect(running.output))
            .await
            .expect("the run ended before the grace period did");

        let last = messages.last().expect("a last message");
        assert_eq!(last.exit_code, 0, "{}", last.message);
        assert_eq!(
            std::fs::read_to_string(&heard).expect("what was heard"),
            "command\ncommand-done\nmember\n"
        );
        assert!(gone(pid).await);
    }

    #[tokio::test]
    async fn a_process_that_left_the_session_does_not_hold_up_the_run() {
        let dir = tempfile::tempdir().expect("a directory");
        let escaped = dir.path().join("escaped.pid");
        let script = format!(
            "import os, time; os.setsid(); open({:?}, 'w').write(str(os.getpid())); time.sleep(60)",
            escaped.display().to_string()
        );
        let running = run_with_grace(
            prepared(
                &[
                    "sh",
                    "-c",
                    "python3 -c \"$1\" & exec sleep 30",
                    "sh",
                    &script,
                ],
                dir.path().join("r1.log"),
            ),
            recorded(),
            LONG_GRACE,
        )
        .expect("started");
        let pid = pid_in(&escaped).await;

        // It holds the output open and SIGTERM to the session does not
        // reach it, so the run ends once the session has and the output
        // has been read for DRAIN, long before the process or the grace
        // period would end.

        running.stopper.stop("muructl got SIGTERM");
        let ended = tokio::time::timeout(ENDS_IN, collect(running.output)).await;
        let _ = std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .status();
        let messages = ended.expect("the run ended without the process that left the session");

        let last = messages.last().expect("a last message");
        assert!(
            last.message.contains("muructl got SIGTERM"),
            "{}",
            last.message
        );
    }

    #[tokio::test]
    async fn a_shutdown_stops_the_commands_under_way_by_its_deadline() {
        let dir = tempfile::tempdir().expect("a directory");
        let underway = Underway::default();
        let mut output = underway
            .run(
                prepared(
                    &[
                        "sh",
                        "-c",
                        "trap '' TERM; echo started; while :; do sleep 0.1; done",
                    ],
                    dir.path().join("r1.log"),
                ),
                recorded(),
            )
            .expect("started");
        assert_eq!(output.recv().await.expect("a line").line, "started");

        // Past SIGTERM, it is killed at the shutdown's deadline, long
        // before its own grace period would end.

        let stopping = Instant::now();
        underway
            .stop_all(
                "muructl serve shut down",
                Some(tokio::time::Instant::now() + Duration::from_millis(300)),
            )
            .await;
        assert!(stopping.elapsed() < STOP_GRACE, "{:?}", stopping.elapsed());

        let messages = collect(output).await;
        let last = messages.last().expect("a last message");
        assert_eq!(last.exit_code, 128 + libc::SIGKILL, "{}", last.message);
        assert!(
            last.message
                .starts_with("stopped because muructl serve shut down; it was killed by signal 9"),
            "{}",
            last.message
        );

        // Once the shutdown has begun, no command starts.

        let refused = underway.run(prepared(&["true"], dir.path().join("r1.log")), recorded());
        assert!(refused.is_err());
    }

    #[tokio::test]
    async fn killing_the_commands_under_way_cuts_the_shutdown_short() {
        let dir = tempfile::tempdir().expect("a directory");
        let underway = Underway::default();
        let mut output = underway
            .run(
                prepared(
                    &[
                        "sh",
                        "-c",
                        "trap '' TERM; echo started; while :; do sleep 0.1; done",
                    ],
                    dir.path().join("r1.log"),
                ),
                recorded(),
            )
            .expect("started");
        assert_eq!(output.recv().await.expect("a line").line, "started");

        // The shutdown would wait out the grace period for a command past
        // SIGTERM; killing them all, as a second Ctrl-C does, ends it.

        let stopping = {
            let underway = underway.clone();

            tokio::spawn(async move {
                underway
                    .stop_all(
                        "muructl run shut down",
                        Some(tokio::time::Instant::now() + LONG_GRACE),
                    )
                    .await;
            })
        };

        tokio::time::sleep(Duration::from_millis(200)).await;
        underway.kill_all();
        tokio::time::timeout(ENDS_IN, stopping)
            .await
            .expect("the shutdown ended once the commands were killed")
            .expect("the shutdown's task");

        let messages = collect(output).await;
        let last = messages.last().expect("a last message");
        assert_eq!(last.exit_code, 128 + libc::SIGKILL, "{}", last.message);
        assert!(
            last.message
                .starts_with("stopped because muructl run shut down; it was killed by signal 9"),
            "{}",
            last.message
        );
    }

    #[tokio::test]
    async fn a_dropped_stopper_leaves_the_command_running() {
        let dir = tempfile::tempdir().expect("a directory");
        let Running { output, stopper } = run(
            prepared(
                &["sh", "-c", "sleep 0.2; echo done"],
                dir.path().join("r1.log"),
            ),
            recorded(),
        )
        .expect("started");
        drop(stopper);
        let messages = collect(output).await;

        let last = messages.last().expect("a last message");
        assert_eq!(last.exit_code, 0, "{}", last.message);
        assert!(last.ok);
        assert!(messages.iter().any(|message| message.line == "done"));
    }

    #[tokio::test]
    async fn a_program_that_is_not_found_ends_with_127() {
        let dir = tempfile::tempdir().expect("a directory");
        let messages = collect(
            run(
                prepared(&["no-such-program-anywhere"], dir.path().join("r1.log")),
                recorded(),
            )
            .expect("started")
            .output,
        )
        .await;

        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].exit_code, 127);
        assert!(messages[0].message.contains("could not be started"));
    }

    /// A record that keeps what it is given, as a development run's does.
    #[derive(Default)]
    struct Kept {
        output: Mutex<Vec<String>>,
        events: Mutex<Vec<String>>,
        ended: Mutex<Vec<(String, i32)>>,
    }

    impl Record for Kept {
        fn output(&self, label: &str, line: &str, _stderr: bool) {
            self.output
                .lock()
                .expect("output")
                .push(format!("[command {label}] {line}"));
        }

        fn event(&self, kind: &str, subject: &str, _level: &'static str, _message: &str) {
            self.events
                .lock()
                .expect("events")
                .push(format!("{kind} {subject}"));
        }

        fn ended(&self, prepared: &Prepared, _run: Option<u64>, ended: &CommandRun) {
            self.ended
                .lock()
                .expect("ended")
                .push((prepared.run_name().to_owned(), ended.exit_code));
        }
    }

    #[tokio::test]
    async fn a_run_with_no_log_is_recorded_by_whoever_started_it() {
        let dir = tempfile::tempdir().expect("a directory");
        let kept = Arc::new(Kept::default());
        let mut command = prepared(&["sh", "-c", "echo hello; exit 3"], dir.path().join("x"));
        command.log = None;
        command.label = "migrate".to_owned();
        command.declared = Some("migrate".to_owned());
        let messages = collect(run(command, kept.clone()).expect("started").output).await;

        assert_eq!(messages.last().expect("a last message").exit_code, 3);
        assert!(!dir.path().join("x").exists());

        let output = kept.output.lock().expect("output").clone();
        assert_eq!(output[0], "[command migrate] hello");
        assert!(
            output[1].starts_with("[command migrate] exited with status 3 after"),
            "{output:?}"
        );
        assert_eq!(
            *kept.events.lock().expect("events"),
            ["command.started shop@r1", "command.failed shop@r1"]
        );
        assert_eq!(
            *kept.ended.lock().expect("ended"),
            [("migrate".to_owned(), 3)]
        );
    }

    #[test]
    fn a_releases_templates_are_resolved_against_the_environment_it_starts_with() {
        let base = vec![("PATH".to_owned(), "/usr/bin".to_owned())];
        let interpreter = Interpreter {
            python: Path::new("/srv/env/bin/python"),
            runtime: None,
            pycache: None,
            bytecode: None,
            base: Some(&base),
            places: &[("MURU_PLACE_TOOLS".to_owned(), "/srv/tools".to_owned())],
        };
        let place = (
            |_: &str, place: &str| {
                Ok(format!(
                    "/srv/{}",
                    place.trim_end_matches(':').replace(':', "/")
                ))
            },
            |_: &str, var: &str| Ok(format!("<{var}>")),
        );
        let templated = |name: &str, text: &str| {
            crate::model::EnvSpec::templated(muru_config::templates::Scope::ENV, name, text)
                .unwrap()
        };
        let resolve = |specs: &[crate::model::EnvSpec]| {
            resolved_environment(
                vec![("SITE_HOST".to_owned(), "shop.example.com".to_owned())],
                specs,
                &interpreter,
                "shop",
                "r2",
                Path::new("/srv/shop"),
                &place,
            )
        };

        // A place, another variable of the tables, one Muru sets, and
        // the variable's own inherited value, to which Muru's addition
        // is made as to any other.

        let specs = [
            crate::model::EnvSpec::plain("SITE_HOST", "shop.example.com"),
            templated("CACHE", "${place:models}/cache/${env:MURU_APP}"),
            templated("PATH", "${env:MURU_PLACE_TOOLS}/bin:${env:PATH}"),
            templated("SEEN", "${env:PATH}"),
            templated("URL", "https://${env:SITE_HOST}/$$"),
        ];
        let env = resolve(&specs).unwrap();
        let get = |name: &str| muru_config::templates::lookup(&env, name).unwrap();

        assert_eq!(get("CACHE"), "/srv/models/cache/shop");
        assert_eq!(get("PATH"), "/srv/env/bin:/srv/tools/bin:/usr/bin");
        assert_eq!(get("SEEN"), "/srv/tools/bin:/usr/bin");
        assert_eq!(get("URL"), "https://shop.example.com/$");

        // What is not set when the environment is built fails it.

        assert_eq!(
            resolve(&[templated("PYTHONPATH", "/x:${env:PYTHONPATH}")]).unwrap_err(),
            "env PYTHONPATH: the template \"/x:${env:PYTHONPATH}\" refers to \
             ${env:PYTHONPATH}, its own variable, which no env table below this one sets and \
             the process does not inherit"
        );
    }
}
